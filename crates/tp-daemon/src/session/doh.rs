//! One forwarder per Xray process. The only possible HTTPS transport is a private
//! Unix socket to an Xray inbound with a fixed destination through that portal.
use domain::base::{
    iana::{Opcode, Rcode},
    Message, MessageBuilder,
};
use domain::rdata::AllRecordData;
use reqwest::{Client, Url};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinSet;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::RunMode;
use tp_subs::DnsPolicy;
use tp_xrayconf::{DohDestination, ProfileDns, RelayPorts};

const QUERY_LIMIT: usize = 64;
const MEDIA: &str = "application/dns-message";
// Xray's DNS reader accepts at most one core buffer per message.
const MAX_PACKET: usize = 8192;
// Leave headroom for both attempts inside Xray’s four-second lookup deadline.
const ATTEMPT: Duration = Duration::from_millis(1800);

pub(super) struct Forwarder {
    pub config: ProfileDns,
    task: JoinSet<()>,
    _dir: tempfile::TempDir,
}

impl crate::Shared {
    pub(super) async fn start_profile_dns(
        &self,
        policy: DnsPolicy,
        mode: RunMode,
        reserved: &[u16],
    ) -> Result<Forwarder, ErrorBody> {
        Forwarder::bind(policy, mode, reserved, || {
            #[cfg(test)]
            if let Some(cert) = &self.doh_test_root {
                return Client::builder().add_root_certificate(cert.clone());
            }
            Client::builder()
        })
        .await
        .map_err(|_| {
            ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                "Could not start profile DNS",
            )
        })
    }
}

impl Forwarder {
    async fn bind(
        policy: DnsPolicy,
        mode: RunMode,
        reserved: &[u16],
        builder: impl Fn() -> reqwest::ClientBuilder,
    ) -> io::Result<Self> {
        // macOS has a 104-byte socket path limit. Avoid long user temp paths.
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let mut destinations = Vec::new();
        let mut servers = Vec::new();
        for (index, url) in policy.into_servers().into_iter().enumerate() {
            let socket = dir.path().join(index.to_string());
            let client = builder()
                .unix_socket(socket.clone())
                .no_proxy()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(ATTEMPT)
                .build()
                .map_err(io::Error::other)?;
            destinations.push(DohDestination {
                socket,
                host: url
                    .host_str()
                    .ok_or(io::ErrorKind::InvalidInput)?
                    .trim_matches(['[', ']'])
                    .to_owned(),
                port: url
                    .port_or_known_default()
                    .ok_or(io::ErrorKind::InvalidInput)?,
            });
            servers.push((url, client));
        }
        let mut task = JoinSet::new();
        let servers = Arc::new(servers);
        let port = listen(&mut task, &servers, reserved).await?;
        // A shared datagram socket per original transport bounds work by
        // outstanding questions instead of the number of idle Xray flows.
        let relay = if mode == RunMode::Tun {
            let mut bind = async |udp| -> io::Result<u16> {
                let socket = UdpSocket::bind(("127.0.0.1", 0)).await?;
                let port = socket.local_addr()?.port();
                task.spawn(relay(Arc::new(socket), servers.clone(), udp));
                Ok(port)
            };
            Some(RelayPorts {
                udp: bind(true).await?,
                tcp: bind(false).await?,
            })
        } else {
            None
        };
        let config = ProfileDns {
            port,
            relay,
            destinations,
        };
        Ok(Self {
            config,
            task,
            _dir: dir,
        })
    }

    pub async fn stop(mut self) {
        self.task.shutdown().await;
    }

    pub async fn stopped(&mut self) {
        self.task.join_next().await;
    }
}

type Servers = Vec<(Url, Client)>;

async fn listen(
    task: &mut JoinSet<()>,
    servers: &Arc<Servers>,
    reserved: &[u16],
) -> io::Result<u16> {
    // Xray binds SOCKS and API only after we write its configuration.
    let mut skipped = Vec::new();
    let listener = loop {
        let socket = TcpListener::bind(("127.0.0.1", 0)).await?;
        if !reserved.contains(&socket.local_addr()?.port()) {
            break socket;
        }
        skipped.push(socket);
    };
    let port = listener.local_addr()?.port();
    task.spawn(serve(listener, servers.clone()));
    Ok(port)
}

async fn serve(listener: TcpListener, servers: Arc<Servers>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            result = listener.accept(), if connections.len() < QUERY_LIMIT => {
                match result {
                    Ok((stream, _)) => { connections.spawn(handle(stream, servers.clone())); }
                    Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted) => continue,
                    Err(_) => return,
                }
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

// Xray opens one tcp+local connection per internal lookup.
async fn handle(mut stream: TcpStream, servers: Arc<Servers>) -> Option<()> {
    let packet = tokio::time::timeout(Duration::from_secs(1), async {
        let len = stream.read_u16().await.ok()? as usize;
        if len > MAX_PACKET {
            return None;
        }
        let mut packet = vec![0; len];
        stream.read_exact(&mut packet).await.ok()?;
        Some(packet)
    })
    .await
    .ok()??;
    let answer = resolve(&packet, &servers, false).await?;
    stream.write_u16(answer.len() as u16).await.ok()?;
    stream.write_all(&answer).await.ok()
}

async fn relay(socket: Arc<UdpSocket>, servers: Arc<Servers>, udp_client: bool) {
    let mut tasks = JoinSet::new();
    let mut buf = [0; MAX_PACKET + 1];
    loop {
        tokio::select! {
            result = socket.recv_from(&mut buf), if tasks.len() < QUERY_LIMIT => {
                let (n, peer) = match result {
                    Ok((n, peer)) if n <= MAX_PACKET && peer.ip().is_loopback() => (n, peer),
                    Ok(_) => continue,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                };
                let packet = buf[..n].to_vec();
                let socket = socket.clone();
                let servers = servers.clone();
                tasks.spawn(async move {
                    if let Some(answer) = resolve(&packet, &servers, udp_client).await {
                        let _ = socket.send_to(&answer, peer).await;
                    }
                });
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
}

async fn resolve(packet: &[u8], servers: &Servers, udp_client: bool) -> Option<Vec<u8>> {
    let query = Message::from_slice(packet).ok()?;
    if query.header().qr()
        || query.header().opcode() != Opcode::QUERY
        || query.sole_question().is_err()
        || query.iter().any(|r| r.is_err())
    {
        return None;
    }
    for (url, client) in servers {
        if let Some(answer) = request(query, url, client).await {
            if udp_client {
                let limit = query
                    .opt()
                    .map_or(512, |opt| opt.udp_payload_size().max(512));
                if answer.len() > usize::from(limit) {
                    // Send a complete question with TC set, never a partial record.
                    let rcode = Message::from_slice(&answer).ok()?.header().rcode();
                    return short_reply(query, rcode, true);
                }
            }
            return Some(answer);
        }
    }
    short_reply(query, Rcode::SERVFAIL, false)
}

fn short_reply(query: &Message<[u8]>, rcode: Rcode, truncated: bool) -> Option<Vec<u8>> {
    let mut answer = MessageBuilder::new_vec()
        .start_answer(query, rcode)
        .ok()?
        .additional();
    answer.header_mut().set_ra(true);
    answer.header_mut().set_tc(truncated);
    if let Some(request) = query.opt() {
        answer
            .opt(|opt| {
                opt.set_udp_payload_size(MAX_PACKET as u16);
                opt.set_dnssec_ok(request.dnssec_ok());
                Ok(())
            })
            .ok()?;
    }
    Some(answer.finish())
}

async fn request(query: &Message<[u8]>, url: &Url, client: &Client) -> Option<Vec<u8>> {
    let mut response = client
        .post(url.clone())
        .header("Accept", MEDIA)
        .header("Content-Type", MEDIA)
        .body(query.as_slice().to_vec())
        .send()
        .await
        .ok()?;
    let media = response
        .headers()
        .get("content-type")?
        .to_str()
        .ok()?
        .split(';')
        .next()?;
    if !response.status().is_success() || !media.trim().eq_ignore_ascii_case(MEDIA) {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_PACKET {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let reply = Message::from_slice(&body).ok()?;
    if !reply.is_answer(query)
        || reply.header().opcode() != Opcode::QUERY
        || reply.header().rcode() == Rcode::SERVFAIL
        || reply.header().tc()
    {
        return None;
    }
    // A well-framed record can still have malformed data, e.g. a three-byte A.
    for item in reply.iter() {
        let (record, _) = item.ok()?;
        record.into_any_record::<AllRecordData<_, _>>().ok()?;
    }
    Some(body)
}

#[cfg(test)]
mod tests;
