//! Proxy HTTP `CONNECT` lokal khusus IPv4 untuk jaringan yang mengembalikan IPv6 NAT64
//! (`64:ff9b::...`) yang timeout (karena `TcpStream::connect` mencoba alamat berurutan tanpa
//! fallback Happy Eyeballs). Aktif hanya bila `BOT_FORCE_IPV4=true`.
//!
//! Keamanan: hanya bind ke `127.0.0.1:0` dan hanya mengizinkan tunnel ke `*.bybit.com:443`.

use std::{net::SocketAddr, time::Duration};

use anyhow::bail;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const MAX_HEADER_BYTES: usize = 4096;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn is_allowed_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    if h.is_empty()
        || !h
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return false;
    }
    h == "bybit.com" || h.ends_with(".bybit.com")
}

/// Parse baris pertama permintaan `CONNECT host:port HTTP/1.x` dengan allowlist `*.bybit.com:443`.
pub fn parse_connect_target(raw: &str) -> Option<(String, u16)> {
    let line = raw.lines().next()?.trim_end_matches('\r');
    let mut parts = line.split(' ');
    let method = parts.next()?;
    let target = parts.next()?;
    let version = parts.next()?;
    if method != "CONNECT" || parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return None;
    }
    let (host, port_str) = target.rsplit_once(':')?;
    let port: u16 = port_str.parse().ok()?;
    if port != 443 || !is_allowed_host(host) {
        return None;
    }
    Some((host.to_ascii_lowercase(), port))
}

async fn read_headers(sock: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    let deadline = tokio::time::Instant::now() + READ_TIMEOUT;
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            return std::str::from_utf8(&buf[..pos]).ok().map(str::to_string);
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return None;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return None;
        }
        let n = tokio::time::timeout(deadline - now, sock.read(&mut chunk))
            .await
            .ok()?
            .ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

async fn connect_ipv4(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await?
        .filter(SocketAddr::is_ipv4)
        .collect();
    let mut last_err = None;
    for addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last_err = Some(e),
            Err(_) => {
                last_err = Some(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timeout koneksi IPv4",
                ));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "tidak ada alamat IPv4",
        )
    }))
}

async fn handle_client(mut client: TcpStream) {
    let Some(headers) = read_headers(&mut client).await else {
        return;
    };
    let Some((host, port)) = parse_connect_target(&headers) else {
        let _ = client
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };
    let mut upstream = match connect_ipv4(&host, port).await {
        Ok(s) => s,
        Err(e) => {
            log::warn!("proxy IPv4 gagal terhubung ke {host}:{port}: {e}");
            let _ = client
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            return;
        }
    };
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
}

/// Baca `BOT_FORCE_IPV4` (ketat: hanya kosong/`false`/`true`). Bila `true`, jalankan proxy
/// `CONNECT` loopback khusus IPv4 dan kembalikan URL-nya (`http://127.0.0.1:<port>`).
pub async fn spawn_from_env() -> anyhow::Result<Option<String>> {
    match std::env::var("BOT_FORCE_IPV4").ok().as_deref() {
        None | Some("") | Some("false") => Ok(None),
        Some("true") => {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let addr = listener.local_addr()?;
            log::info!("proxy IPv4 Bybit aktif di http://{addr}");
            tokio::spawn(async move {
                loop {
                    let Ok((sock, _)) = listener.accept().await else {
                        continue;
                    };
                    tokio::spawn(handle_client(sock));
                }
            });
            Ok(Some(format!("http://{addr}")))
        }
        Some(other) => bail!("BOT_FORCE_IPV4 harus 'true' atau 'false', bukan '{other}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_only_bybit_port_443_connect() {
        assert_eq!(
            parse_connect_target("CONNECT stream-demo.bybit.com:443 HTTP/1.1\r\nHost: x"),
            Some(("stream-demo.bybit.com".into(), 443))
        );
        assert_eq!(
            parse_connect_target("CONNECT API-DEMO.BYBIT.COM:443 HTTP/1.0"),
            Some(("api-demo.bybit.com".into(), 443))
        );
        assert_eq!(
            parse_connect_target("CONNECT bybit.com:443 HTTP/1.1"),
            Some(("bybit.com".into(), 443))
        );
        assert!(parse_connect_target("CONNECT evil.com:443 HTTP/1.1").is_none());
        assert!(parse_connect_target("CONNECT bybit.com.evil.com:443 HTTP/1.1").is_none());
        assert!(parse_connect_target("CONNECT notbybit.com:443 HTTP/1.1").is_none());
        assert!(parse_connect_target("CONNECT stream-demo.bybit.com:80 HTTP/1.1").is_none());
        assert!(parse_connect_target("GET https://api-demo.bybit.com/ HTTP/1.1").is_none());
    }

    #[tokio::test]
    async fn proxy_rejects_disallowed_target() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            handle_client(sock).await;
        });
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await
            .unwrap();
        let mut resp = String::new();
        client.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "{resp}");
    }
}
