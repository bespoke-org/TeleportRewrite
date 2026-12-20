//! One forwarder per Xray process. The only possible HTTPS transport is a private
//! Unix socket to an Xray inbound with a fixed destination through that portal.
use crate::protection::Pins;
use domain::base::{
    iana::{Class, Opcode, Rcode, Rtype},
    message_builder::StaticCompressor,
    Message, MessageBuilder,
};
use domain::rdata::{Aaaa, AllRecordData, A};
use reqwest::{Client, Url};
use std::io;
use std::net::IpAddr;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinSet;
use tp_contract::error::{ErrorBody, ErrorCode};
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
        policy: Option<DnsPolicy>,
        tunnel_pins: Option<&Pins>,
        reserved: &[u16],
    ) -> Result<Option<Forwarder>, ErrorBody> {
        let Some(policy) = policy else {
            return Ok(None);
        };
        Forwarder::bind(policy, tunnel_pins, reserved, || {
            #[cfg(test)]
            if let Some(cert) = &self.doh_test_root {
                return Client::builder().add_root_certificate(cert.clone());
            }
            Client::builder()
        })
        .await
        .map(Some)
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
        tunnel_pins: Option<&Pins>,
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
        let pins = tunnel_pins
            .map(tp_xrayconf::normalized_pins)
            .transpose()
            .map_err(io::Error::other)?
            .unwrap_or_default();
        let resolver = Arc::new(Resolver { servers, pins });
        let internal_tcp_port = listen(&mut task, &resolver, reserved).await?;
        // A shared datagram socket per original transport bounds work by
        // outstanding questions instead of the number of idle Xray flows.
        let relay = if tunnel_pins.is_some() {
            let mut bind = async |transport| -> io::Result<u16> {
                let socket = UdpSocket::bind(("127.0.0.1", 0)).await?;
                let port = socket.local_addr()?.port();
                task.spawn(relay(Arc::new(socket), resolver.clone(), transport));
                Ok(port)
            };
            Some(RelayPorts {
                udp: bind(Transport::Udp).await?,
                tcp: bind(Transport::Tcp).await?,
            })
        } else {
            None
        };
        let config = ProfileDns {
            internal_tcp_port,
            relay,
            destinations,
        };
        Ok(Self {
            config,
            task,
            _dir: dir,
        })
    }

    pub(super) async fn wait_ready(&mut self) -> Result<(), ErrorBody> {
        while_running(&mut self.task, wait_for_sockets(&self.config)).await
    }

    pub async fn stop(mut self) {
        self.task.shutdown().await;
    }

    pub async fn stopped(&mut self) {
        self.task.join_next().await;
    }
}

// Fail before polling a ready commit if a listener has already exited.
async fn while_running<T>(
    task: &mut JoinSet<()>,
    operation: impl std::future::Future<Output = Result<T, ErrorBody>>,
) -> Result<T, ErrorBody> {
    let stopped = || {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            "Profile DNS stopped unexpectedly",
        )
    };
    tokio::select! {
        biased;
        _ = task.join_next() => Err(stopped()),
        result = operation => {
            if task.try_join_next().is_some() {
                return Err(stopped());
            }
            result
        }
    }
}

pub(super) async fn during_startup<T>(
    dns: &mut Option<Forwarder>,
    operation: impl std::future::Future<Output = Result<T, ErrorBody>>,
) -> Result<T, ErrorBody> {
    match dns {
        Some(dns) => while_running(&mut dns.task, operation).await,
        None => operation.await,
    }
}

async fn wait_for_sockets(config: &ProfileDns) -> Result<(), ErrorBody> {
    // Connecting to dokodemo-door would open a stream to the resolver.
    // Xray creates these paths in our fresh directory when binding.
    tokio::time::timeout(Duration::from_secs(5), async {
        for dest in &config.destinations {
            while !dest
                .socket
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_socket())
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    })
    .await
    .map_err(|_| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            "Xray did not open the profile DNS sockets",
        )
    })
}

struct Resolver {
    servers: Vec<(Url, Client)>,
    pins: Pins,
}

#[derive(Clone, Copy)]
enum Transport {
    Udp,
    Tcp,
}

async fn listen(
    task: &mut JoinSet<()>,
    resolver: &Arc<Resolver>,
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
    task.spawn(serve(listener, resolver.clone()));
    Ok(port)
}

async fn serve(listener: TcpListener, resolver: Arc<Resolver>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            result = listener.accept(), if connections.len() < QUERY_LIMIT => {
                match result {
                    Ok((stream, _)) => { connections.spawn(handle(stream, resolver.clone())); }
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
async fn handle(mut stream: TcpStream, resolver: Arc<Resolver>) -> Option<()> {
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
    let answer = resolve(&packet, &resolver, Transport::Tcp).await?;
    stream.write_u16(answer.len() as u16).await.ok()?;
    stream.write_all(&answer).await.ok()
}

async fn relay(socket: Arc<UdpSocket>, resolver: Arc<Resolver>, transport: Transport) {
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
                let resolver = resolver.clone();
                tasks.spawn(async move {
                    if let Some(answer) = resolve(&packet, &resolver, transport).await {
                        let _ = socket.send_to(&answer, peer).await;
                    }
                });
            }
            _ = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
}

async fn resolve(packet: &[u8], resolver: &Resolver, transport: Transport) -> Option<Vec<u8>> {
    let query = Message::from_slice(packet).ok()?;
    if query.header().qr()
        || query.header().opcode() != Opcode::QUERY
        || query.iter().any(|r| r.is_err())
    {
        return None;
    }
    let question = query.sole_question().ok()?;
    let limit = match transport {
        Transport::Udp => usize::from(
            query
                .opt()
                .map_or(512, |opt| opt.udp_payload_size().max(512)),
        ),
        Transport::Tcp => MAX_PACKET,
    };
    // Xray's static host answers ignore EDNS. Use the same startup pins for
    // tunnel clients here so every reply respects the original transport.
    if question.qclass() == Class::IN && matches!(question.qtype(), Rtype::A | Rtype::AAAA) {
        if let Some(ips) = resolver
            .pins
            .get(&question.qname().to_string().to_ascii_lowercase())
        {
            let answer = local_reply(query, Rcode::NOERROR, false, ips)?;
            return fit_reply(query, answer, limit);
        }
    }
    for (url, client) in &resolver.servers {
        if let Some(answer) = request(query, url, client).await {
            return fit_reply(query, answer, limit);
        }
    }
    local_reply(query, Rcode::SERVFAIL, false, &[])
}

fn fit_reply(query: &Message<[u8]>, answer: Vec<u8>, limit: usize) -> Option<Vec<u8>> {
    if answer.len() > MAX_PACKET {
        return local_reply(query, Rcode::SERVFAIL, false, &[]);
    }
    if answer.len() <= limit {
        return Some(answer);
    }
    let rcode = Message::from_slice(&answer).ok()?.header().rcode();
    local_reply(query, rcode, true, &[])
}

fn local_reply(
    query: &Message<[u8]>,
    rcode: Rcode,
    truncated: bool,
    pins: &[IpAddr],
) -> Option<Vec<u8>> {
    let question = query.sole_question().ok()?;
    let mut answer = MessageBuilder::from_target(StaticCompressor::new(Vec::new()))
        .ok()?
        .start_answer(query, rcode)
        .ok()?;
    answer.header_mut().set_ra(true);
    answer.header_mut().set_tc(truncated);
    // Match Xray's ten-second TTL for its own static host lookups.
    for ip in pins {
        match (question.qtype(), ip) {
            (Rtype::A, IpAddr::V4(ip)) => answer.push((question.qname(), 10, A::from(*ip))).ok()?,
            (Rtype::AAAA, IpAddr::V6(ip)) => {
                answer.push((question.qname(), 10, Aaaa::from(*ip))).ok()?
            }
            _ => continue,
        }
    }
    let mut answer = answer.additional();
    if let Some(request) = query.opt() {
        answer
            .opt(|opt| {
                opt.set_udp_payload_size(MAX_PACKET as u16);
                opt.set_dnssec_ok(request.dnssec_ok());
                Ok(())
            })
            .ok()?;
    }
    Some(answer.finish().into_target())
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
    let (_, mut answers, mut authority, mut additional) = reply.sections().ok()?;
    // Xray collects every address in the answer section, even for an
    // unrelated owner. Follow aliases before handing it an address reply.
    let question = query.sole_question().ok()?;
    if matches!(question.qtype(), Rtype::A | Rtype::AAAA) {
        let owner = reply.canonical_name()?;
        for item in answers {
            let record = item.ok()?;
            if matches!(record.rtype(), Rtype::A | Rtype::AAAA | Rtype::CNAME)
                && record.class() != question.qclass()
            {
                return None;
            }
            if matches!(record.rtype(), Rtype::A | Rtype::AAAA)
                && (record.rtype() != question.qtype() || record.owner() != owner)
            {
                return None;
            }
        }
    }
    for (records, mut allow_opt) in [
        (&mut answers, false),
        (&mut authority, false),
        (&mut additional, true),
    ] {
        for item in records {
            let record = item.ok()?;
            if record.rtype() == Rtype::OPT {
                // RFC 6891 permits just one root-owned OPT in the additional section.
                if !allow_opt || !record.owner().is_root() {
                    return None;
                }
                allow_opt = false;
            }
            // A well-framed record can still have malformed data, e.g. a three-byte A.
            record.into_any_record::<AllRecordData<_, _>>().ok()?;
        }
    }
    (additional.pos() == body.len()).then_some(body)
}

#[cfg(test)]
mod tests;
