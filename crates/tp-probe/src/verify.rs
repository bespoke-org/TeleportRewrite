//! Check traffic on the running session. Latency probes use a separate Xray
//! process and accept any first byte, neither of which establishes readiness.

use super::{socks5_connect, Prober, DEFAULT_PROBE_URL, PROBE_DEADLINE};
use std::ffi::CString;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{lookup_host, TcpSocket, TcpStream};
use tp_contract::error::{ErrorBody, ErrorCode};

#[derive(Clone, Copy)]
pub enum SessionPath<'a> {
    Socks(SocketAddr),
    Tun(&'a str),
}

/// An explicit offline target must never trigger a public fallback.
pub async fn verify_session(path: SessionPath<'_>, url: &str) -> Result<(), ErrorBody> {
    let fallback =
        (url == DEFAULT_PROBE_URL).then_some("http://connectivitycheck.gstatic.com/generate_204");
    for target in [Some(url), fallback].into_iter().flatten() {
        let probe = Prober::new(target)?;
        if matches!(
            tokio::time::timeout(PROBE_DEADLINE, probe.check(path)).await,
            Ok(Some(()))
        ) {
            return Ok(());
        }
    }
    Err(ErrorBody::new(
        ErrorCode::DatapathUnavailable,
        "Could not verify internet access through the selected portal. Check your network or try another portal.",
    ))
}

impl Prober {
    async fn check(&self, path: SessionPath<'_>) -> Option<()> {
        let mut stream = match path {
            SessionPath::Socks(proxy) => {
                socks5_connect(proxy, &self.host, self.port, Instant::now() + self.deadline)
                    .await
                    .ok()?
            }
            SessionPath::Tun(interface) => {
                let mut addresses = lookup_host((self.host.as_str(), self.port)).await.ok()?;
                let addr = addresses.find(SocketAddr::is_ipv4)?;
                // Only IPv4 is tunneled. An ordinary connect could follow a more
                // specific route on the uplink, or another VPN's default route.
                let name = CString::new(interface).ok()?;
                // SAFETY: name is a live NUL-terminated interface name.
                let index = NonZeroU32::new(unsafe { libc::if_nametoindex(name.as_ptr()) })?;
                let socket = TcpSocket::new_v4().ok()?;
                socket2::SockRef::from(&socket)
                    .bind_device_by_index_v4(Some(index))
                    .ok()?;
                socket.connect(addr).await.ok()?
            }
        };
        stream.write_all(self.request().as_bytes()).await.ok()?;
        expect_no_content(&mut stream).await
    }
}

// Reject redirects, login pages, truncated replies and oversized headers.
async fn expect_no_content(stream: &mut TcpStream) -> Option<()> {
    let mut buf = [0; 8192];
    let mut used = 0;
    loop {
        let n = stream.read(&mut buf[used..]).await.ok()?;
        if n == 0 {
            return None;
        }
        let start = used.saturating_sub(3);
        used += n;
        if buf[start..used].windows(4).any(|w| w == b"\r\n\r\n") {
            return (buf.starts_with(b"HTTP/1.1 204 ") || buf.starts_with(b"HTTP/1.0 204 "))
                .then_some(());
        }
    }
}
