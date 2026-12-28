//! Metrik Prometheus untuk engine. Pembaruan dari callback strategi hanya operasi atomik
//! (tanpa I/O, tanpa lock); server HTTP `/metrics` berjalan di task latar dan hanya membaca.
//!
//! Ditulis sendiri tanpa crate tambahan: hanya tujuh metrik, format teks Prometheus sederhana.

use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

pub const DEFAULT_ADDR: &str = "127.0.0.1:9898";

/// Nilai gauge float disimpan sebagai bit di `AtomicU64`.
pub struct Metrics {
    orders_submitted: AtomicU64,
    orders_rejected: AtomicU64,
    errors: AtomicU64,
    equity_bits: AtomicU64,
    open_positions: AtomicU64,
    killed: AtomicU64,
    last_bar_secs: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            orders_submitted: AtomicU64::new(0),
            orders_rejected: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            // NaN sampai bar pertama, agar grafik tidak menampilkan ekuitas 0 palsu.
            equity_bits: AtomicU64::new(f64::NAN.to_bits()),
            open_positions: AtomicU64::new(0),
            killed: AtomicU64::new(0),
            last_bar_secs: AtomicU64::new(0),
        }
    }
}

impl Metrics {
    pub fn order_submitted(&self) {
        self.orders_submitted.fetch_add(1, Relaxed);
    }

    /// Entry ditolak RiskGuard.
    pub fn order_rejected(&self) {
        self.orders_rejected.fetch_add(1, Relaxed);
    }

    pub fn error(&self) {
        self.errors.fetch_add(1, Relaxed);
    }

    pub fn on_bar(&self, equity: f64, in_position: bool, killed: bool, bar_ts_ns: u64) {
        self.equity_bits.store(equity.to_bits(), Relaxed);
        self.open_positions.store(u64::from(in_position), Relaxed);
        self.killed.store(u64::from(killed), Relaxed);
        self.last_bar_secs.store(bar_ts_ns / 1_000_000_000, Relaxed);
    }

    /// Teks format eksposisi Prometheus.
    pub fn render(&self) -> String {
        let equity = f64::from_bits(self.equity_bits.load(Relaxed));
        let mut out = String::new();
        let mut put = |name: &str, kind: &str, help: &str, value: String| {
            out.push_str(&format!(
                "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}\n"
            ));
        };
        let load = |a: &AtomicU64| a.load(Relaxed).to_string();
        put(
            "bot_orders_submitted_total",
            "counter",
            "Order yang dikirim ke bursa.",
            load(&self.orders_submitted),
        );
        put(
            "bot_orders_rejected_total",
            "counter",
            "Entry yang ditolak RiskGuard.",
            load(&self.orders_rejected),
        );
        put(
            "bot_errors_total",
            "counter",
            "Error yang tercatat di engine.",
            load(&self.errors),
        );
        put(
            "bot_equity_usdt",
            "gauge",
            "Ekuitas akun dalam USDT pada bar terakhir.",
            if equity.is_nan() {
                "NaN".into()
            } else {
                equity.to_string()
            },
        );
        put(
            "bot_open_positions",
            "gauge",
            "Jumlah posisi terbuka.",
            load(&self.open_positions),
        );
        put(
            "bot_killed",
            "gauge",
            "1 bila kill switch aktif.",
            load(&self.killed),
        );
        put(
            "bot_last_bar_timestamp_seconds",
            "gauge",
            "Waktu bar terakhir yang diproses (detik epoch).",
            load(&self.last_bar_secs),
        );
        out
    }
}

/// Hanya loopback yang diterima: metrik tidak boleh terbuka ke jaringan.
pub fn parse_loopback_addr(s: &str) -> anyhow::Result<SocketAddr> {
    let addr: SocketAddr = s.parse()?;
    anyhow::ensure!(
        is_loopback(addr.ip()),
        "alamat metrik harus loopback, bukan {addr}"
    );
    Ok(addr)
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

/// Jalankan server `/metrics` di task latar. Setiap kegagalan hanya dicatat; engine jalan terus.
/// Alamat dari `BOT_METRICS_ADDR` (bawaan [`DEFAULT_ADDR`]); non-loopback menonaktifkan metrik.
pub async fn spawn_from_env(metrics: Arc<Metrics>) {
    let raw = std::env::var("BOT_METRICS_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.into());
    let addr = match parse_loopback_addr(&raw) {
        Ok(a) => a,
        Err(e) => {
            log::error!("metrik dinonaktifkan: {e}");
            return;
        }
    };
    let listener = match TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            log::error!("metrik dinonaktifkan: bind {addr} gagal: {e}");
            return;
        }
    };
    log::info!("metrik Prometheus di http://{addr}/metrics");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            let m = metrics.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n =
                    tokio::time::timeout(std::time::Duration::from_secs(5), sock.read(&mut buf))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(0);
                let ok = buf[..n].starts_with(b"GET /metrics ");
                let (status, body) = if ok {
                    ("200 OK", m.render())
                } else {
                    ("404 Not Found", String::new())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_contains_all_metric_names() {
        let m = Metrics::default();
        m.order_submitted();
        m.order_rejected();
        m.error();
        m.on_bar(1234.5, true, true, 1_700_000_000_000_000_000);
        let text = m.render();
        for name in [
            "bot_orders_submitted_total 1",
            "bot_orders_rejected_total 1",
            "bot_errors_total 1",
            "bot_equity_usdt 1234.5",
            "bot_open_positions 1",
            "bot_killed 1",
            "bot_last_bar_timestamp_seconds 1700000000",
        ] {
            assert!(text.contains(name), "tidak ada: {name}\n{text}");
        }
    }

    #[test]
    fn equity_is_nan_before_first_bar() {
        assert!(Metrics::default().render().contains("bot_equity_usdt NaN"));
    }

    #[test]
    fn rejects_non_loopback_addresses() {
        assert!(parse_loopback_addr("127.0.0.1:9898").is_ok());
        assert!(parse_loopback_addr("[::1]:9898").is_ok());
        assert!(parse_loopback_addr("0.0.0.0:9898").is_err());
        assert!(parse_loopback_addr("192.168.1.5:9898").is_err());
        assert!(parse_loopback_addr("bukan-alamat").is_err());
    }

    #[tokio::test]
    async fn serves_metrics_over_http() {
        // Port acak lewat bind sementara lalu dipakai ulang oleh spawn_from_env.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // SAFETY: hanya tes ini yang menyentuh BOT_METRICS_ADDR.
        unsafe { std::env::set_var("BOT_METRICS_ADDR", format!("127.0.0.1:{port}")) };
        spawn_from_env(Arc::new(Metrics::default())).await;
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        s.write_all(b"GET /metrics HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200"));
        assert!(out.contains("bot_killed 0"));
    }
}
