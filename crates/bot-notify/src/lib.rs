//! Notifikasi Telegram: non-blocking dan fail-safe. Kegagalan kirim hanya di-log,
//! tidak pernah menghentikan atau menunda pemanggil.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use teloxide::prelude::*;
use teloxide::types::ChatId;
use tokio::sync::mpsc;

const KAPASITAS_ANTREAN: usize = 64;
/// Jeda minimum antar log peringatan "antrean penuh".
const JEDA_LOG_PENUH: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub enum Event {
    Heartbeat {
        mode: String,
        equity: Option<f64>,
        killed: bool,
        uptime_secs: u64,
    },
    Order {
        symbol: String,
        side: String,
        qty: f64,
        price: Option<f64>,
        status: String,
    },
    Error {
        context: String,
        message: String,
    },
    KillSwitch {
        source: String,
        reason: String,
    },
}

impl Event {
    /// Teks Bahasa Indonesia; tidak memuat token, URL, atau rahasia.
    pub fn format(&self) -> String {
        match self {
            Event::Heartbeat {
                mode,
                equity,
                killed,
                uptime_secs,
            } => {
                let eq = equity.map_or("-".to_string(), |e| format!("{e:.2}"));
                let ks = if *killed { "AKTIF" } else { "nonaktif" };
                format!(
                    "💓 Heartbeat\nMode: {mode}\nEkuitas: {eq}\nKill switch: {ks}\nUptime: {}j {}m",
                    uptime_secs / 3600,
                    uptime_secs % 3600 / 60
                )
            }
            Event::Order {
                symbol,
                side,
                qty,
                price,
                status,
            } => {
                let harga = price.map_or("pasar".to_string(), |p| format!("{p}"));
                format!(
                    "📈 Order {symbol}\nSisi: {side}\nJumlah: {qty}\nHarga: {harga}\nStatus: {status}"
                )
            }
            Event::Error { context, message } => {
                format!("⚠️ Error di {context}\n{message}")
            }
            Event::KillSwitch { source, reason } => {
                format!("🛑 KILL SWITCH aktif\nSumber: {source}\nAlasan: {reason}")
            }
        }
    }
}

/// Tujuan pengiriman pesan; di tes diganti sink palsu.
trait Sink: Send + 'static {
    fn kirim(
        &mut self,
        teks: String,
    ) -> impl std::future::Future<Output = Result<(), String>> + Send;
}

struct Telegram {
    bot: Bot,
    chat: ChatId,
}

impl Sink for Telegram {
    async fn kirim(&mut self, teks: String) -> Result<(), String> {
        // Error teloxide bisa memuat URL berisi token: hanya jenis error yang dilaporkan.
        self.bot
            .send_message(self.chat, teks)
            .await
            .map(|_| ())
            .map_err(|e| {
                match e {
                    teloxide::RequestError::Api(_) => "ditolak API Telegram",
                    teloxide::RequestError::Network(_) => "jaringan",
                    teloxide::RequestError::RetryAfter(_) => "rate limit",
                    _ => "lainnya",
                }
                .to_string()
            })
    }
}

#[derive(Default)]
struct Status {
    mode: String,
    equity: Option<f64>,
    killed: bool,
}

#[derive(Clone)]
pub struct Notifier {
    tx: Option<mpsc::Sender<Event>>,
    status: Arc<Mutex<Status>>,
    mulai: Instant,
    log_penuh: Arc<AtomicU64>,
    _hidup: Arc<AtomicBool>,
}

/// Token dan chat id valid hanya bila keduanya terisi dan chat id berupa angka.
fn parse_kredensial(token: &str, chat: &str) -> Option<(String, i64)> {
    let (token, chat) = (token.trim(), chat.trim());
    if token.is_empty() || chat.is_empty() {
        return None;
    }
    Some((token.to_string(), chat.parse().ok()?))
}

impl Notifier {
    pub fn disabled() -> Notifier {
        Notifier {
            tx: None,
            status: Arc::default(),
            mulai: Instant::now(),
            log_penuh: Arc::new(AtomicU64::new(0)),
            _hidup: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn from_env() -> Notifier {
        let token = std::env::var("TELEGRAM_BOT_TOKEN").unwrap_or_default();
        let chat = std::env::var("TELEGRAM_CHAT_ID").unwrap_or_default();
        Self::dari_kredensial(&token, &chat)
    }

    fn dari_kredensial(token: &str, chat: &str) -> Notifier {
        let Some((token, chat)) = parse_kredensial(token, chat) else {
            tracing::info!(
                "notifikasi Telegram nonaktif: TELEGRAM_BOT_TOKEN/TELEGRAM_CHAT_ID kosong atau tidak valid"
            );
            return Self::disabled();
        };
        if tokio::runtime::Handle::try_current().is_err() {
            tracing::warn!("notifikasi Telegram nonaktif: tidak ada runtime Tokio");
            return Self::disabled();
        }
        Self::with_sink(Telegram {
            bot: Bot::new(token),
            chat: ChatId(chat),
        })
    }

    /// Harus dipanggil di dalam runtime Tokio.
    fn with_sink(mut sink: impl Sink) -> Notifier {
        let (tx, mut rx) = mpsc::channel::<Event>(KAPASITAS_ANTREAN);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let Err(e) = sink.kirim(ev.format()).await {
                    tracing::warn!("kirim notifikasi Telegram gagal: {e}");
                }
            }
        });
        Notifier {
            tx: Some(tx),
            ..Self::disabled()
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.tx.is_some()
    }

    /// Tidak pernah menunggu: antrean penuh atau tertutup berarti pesan dibuang.
    pub fn send(&self, ev: Event) {
        let Some(tx) = &self.tx else { return };
        if tx.try_send(ev).is_err() {
            let kini = self.mulai.elapsed().as_secs() + 1;
            let terakhir = self.log_penuh.load(Ordering::Relaxed);
            if terakhir == 0 || kini - terakhir >= JEDA_LOG_PENUH.as_secs() {
                self.log_penuh.store(kini, Ordering::Relaxed);
                tracing::warn!("antrean notifikasi penuh atau tertutup; pesan dibuang");
            }
        }
    }

    pub fn set_status(&self, mode: &str, equity: Option<f64>, killed: bool) {
        if let Ok(mut s) = self.status.lock() {
            s.mode = mode.to_string();
            s.equity = equity;
            s.killed = killed;
        }
    }

    pub fn spawn_heartbeat(&self, every: Duration) {
        if !self.is_enabled() || every.is_zero() {
            return;
        }
        let n = self.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(every);
            iv.tick().await; // tick pertama langsung; lewati
            loop {
                iv.tick().await;
                let (mode, equity, killed) = match n.status.lock() {
                    Ok(s) => (s.mode.clone(), s.equity, s.killed),
                    Err(_) => continue,
                };
                n.send(Event::Heartbeat {
                    mode,
                    equity,
                    killed,
                    uptime_secs: n.mulai.elapsed().as_secs(),
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tahan; // sink yang tidak pernah selesai: antrean tidak terkuras
    impl Sink for Tahan {
        async fn kirim(&mut self, _: String) -> Result<(), String> {
            std::future::pending().await
        }
    }

    struct Catat(mpsc::UnboundedSender<String>);
    impl Sink for Catat {
        async fn kirim(&mut self, t: String) -> Result<(), String> {
            let _ = self.0.send(t);
            Ok(())
        }
    }

    fn err() -> Event {
        Event::Error {
            context: "ctx".into(),
            message: "pesan".into(),
        }
    }

    #[test]
    fn mati_bila_kredensial_kosong_atau_tidak_valid() {
        assert!(parse_kredensial("", "").is_none());
        assert!(parse_kredensial("tok", "").is_none());
        assert!(parse_kredensial("", "123").is_none());
        assert!(parse_kredensial("tok", "abc").is_none());
        assert_eq!(
            parse_kredensial(" tok ", " -100 "),
            Some(("tok".into(), -100))
        );
        assert!(!Notifier::dari_kredensial("", "").is_enabled());
    }

    #[test]
    fn mati_tanpa_runtime() {
        assert!(!Notifier::dari_kredensial("tok", "1").is_enabled());
    }

    #[test]
    fn send_dan_heartbeat_noop_saat_mati() {
        let n = Notifier::disabled();
        n.send(err());
        n.set_status("demo", Some(1.0), false);
        n.spawn_heartbeat(Duration::from_secs(1)); // tanpa runtime: tidak panik
    }

    #[tokio::test]
    async fn antrean_penuh_tidak_memblokir() {
        let n = Notifier::with_sink(Tahan);
        let t = Instant::now();
        for _ in 0..(KAPASITAS_ANTREAN * 10) {
            n.send(err());
        }
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn pesan_terkirim_ke_sink() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let n = Notifier::with_sink(Catat(tx));
        n.send(err());
        assert!(rx.recv().await.unwrap().contains("pesan"));
    }

    #[tokio::test(start_paused = true)]
    async fn heartbeat_memakai_status_terakhir() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let n = Notifier::with_sink(Catat(tx));
        n.set_status("demo", Some(1234.5), true);
        n.spawn_heartbeat(Duration::from_secs(3600));
        let t = rx.recv().await.unwrap();
        assert!(
            t.contains("Heartbeat")
                && t.contains("demo")
                && t.contains("1234.50")
                && t.contains("AKTIF")
        );
    }

    #[test]
    fn format_tiap_event() {
        let h = Event::Heartbeat {
            mode: "demo".into(),
            equity: None,
            killed: false,
            uptime_secs: 7260,
        }
        .format();
        assert!(
            h.contains("Heartbeat")
                && h.contains("demo")
                && h.contains("2j 1m")
                && h.contains("nonaktif")
        );
        let o = Event::Order {
            symbol: "BTCUSDT".into(),
            side: "Buy".into(),
            qty: 0.001,
            price: Some(50000.0),
            status: "Filled".into(),
        }
        .format();
        assert!(
            o.contains("BTCUSDT")
                && o.contains("Buy")
                && o.contains("50000")
                && o.contains("Filled")
        );
        assert!(err().format().contains("ctx") && err().format().contains("pesan"));
        let k = Event::KillSwitch {
            source: "web".into(),
            reason: "manual".into(),
        }
        .format();
        assert!(k.contains("KILL SWITCH") && k.contains("web") && k.contains("manual"));
    }
}
