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
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::RunMode;
use tp_subs::DnsPolicy;
use tp_xrayconf::{DohDestination, ProfileDns};

const CONNECTION_LIMIT: usize = 64;
const MEDIA: &str = "application/dns-message";
// Xray's DNS TCP reader accepts at most one core buffer per message.
const MAX_PACKET: usize = 8192;
// Leave headroom for both attempts inside Xray’s four-second lookup deadline.
const ATTEMPT: Duration = Duration::from_millis(1800);

pub(super) struct Forwarder {
    pub config: ProfileDns,
    task: JoinSet<()>,
    _dir: tempfile::TempDir,
}

impl Forwarder {
    pub async fn start(
        policy: DnsPolicy,
        mode: RunMode,
        reserved: &[u16],
    ) -> Result<Self, ErrorBody> {
        Self::bind(policy, mode, reserved, Client::builder)
            .await
            .map_err(|_| {
                ErrorBody::new(
                    ErrorCode::DatapathUnavailable,
                    "Could not start profile DNS",
                )
            })
    }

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
        for (index, url) in policy.servers.into_iter().enumerate() {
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
                    .host()
                    .unwrap()
                    .to_string()
                    .trim_matches(['[', ']'])
                    .to_owned(),
                port: url.port_or_known_default().unwrap(),
            });
            servers.push((url, client));
        }
        let mut task = JoinSet::new();
        let servers = Arc::new(servers);
        let port = listen(&mut task, &servers, reserved).await?;
        // Xray holds the non-address TCP relay open per flow. Give short-lived
        // internal A/AAAA lookups independent capacity even when all relays are idle.
        let relay_port = if mode == RunMode::Tun {
            Some(listen(&mut task, &servers, reserved).await?)
        } else {
            None
        };
        let config = ProfileDns {
            port,
            relay_port,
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
            result = listener.accept(), if connections.len() < CONNECTION_LIMIT => {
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

async fn handle(mut stream: TcpStream, servers: Arc<Servers>) -> Option<()> {
    loop {
        tokio::time::timeout(Duration::from_secs(30), async {
            let len = stream.read_u16().await.ok()? as usize;
            if len > MAX_PACKET {
                return None;
            }
            let mut packet = vec![0; len];
            stream.read_exact(&mut packet).await.ok()?;
            let query = Message::from_slice(&packet).ok()?;
            if query.header().qr()
                || query.header().opcode() != Opcode::QUERY
                || query.sole_question().is_err()
                || query.iter().any(|r| r.is_err())
            {
                return None;
            }
            let answer = resolve(query, &servers).await?;
            stream.write_u16(answer.len() as u16).await.ok()?;
            stream.write_all(&answer).await.ok()
        })
        .await
        .ok()??;
        // Xray reuses this TCP connection for the entire inbound flow. A/AAAA
        // traffic can keep that flow alive without sending another frame here.
        if stream.peek(&mut [0]).await.ok()? == 0 {
            return Some(());
        }
    }
}

async fn resolve(query: &Message<[u8]>, servers: &Servers) -> Option<Vec<u8>> {
    for (url, client) in servers {
        if let Some(answer) = request(query, url, client).await {
            return Some(answer);
        }
    }
    let mut answer = MessageBuilder::new_vec()
        .start_answer(query, Rcode::SERVFAIL)
        .ok()?;
    answer.header_mut().set_ra(true);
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
