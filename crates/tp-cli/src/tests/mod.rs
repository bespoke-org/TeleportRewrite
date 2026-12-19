use super::*;
use clap::Parser;
use tp_contract::model::{DaemonDiagnostics, DaemonHello, NodeId, NodeView};
use tp_contract::protocol::{Request, Response};

mod arguments;
mod catalog;
mod completion;
mod connection;
mod diagnostics;
mod status;

fn parse(args: &[&str]) -> Cli {
    Cli::try_parse_from(args).expect("valid arguments")
}

struct TestDaemon {
    server: tp_ipc::Server,
}

impl TestDaemon {
    async fn new(name: &str) -> Self {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::env::temp_dir().join(format!("tp-{}-{name}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("s")).await.unwrap();
        Self { server }
    }

    fn cli(&self, args: &[&str]) -> Cli {
        let path = self.server.path().to_str().unwrap();
        parse(&[&["tp", "--socket", path][..], args].concat())
    }

    async fn handshake(&self, capabilities: Vec<Capability>) -> tp_ipc::Connection {
        self.hello(capabilities, false, None).await
    }

    async fn hello(
        &self,
        capabilities: Vec<Capability>,
        request_diagnostics: bool,
        diagnostics: Option<DaemonDiagnostics>,
    ) -> tp_ipc::Connection {
        let mut conn = self.server.accept().await.unwrap();
        let hello = Request::Hello {
            client_version: CLIENT_VERSION.into(),
            protocol_version: tp_contract::PROTOCOL_VERSION,
            diagnostics: request_diagnostics,
        };
        let response = DaemonHello {
            daemon_version: "test".into(),
            protocol_version: tp_contract::PROTOCOL_VERSION,
            capabilities,
            pid: 1,
            started_at_ms: 1,
            diagnostics,
        };
        reply(&mut conn, hello, Response::Hello(response)).await;
        conn
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        let path = self.server.path();
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir(path.parent().unwrap());
    }
}

async fn subscribe(conn: &mut tp_ipc::Connection, topics: &[Topic]) {
    let topics = topics.to_vec();
    let request = Request::Subscribe {
        topics: topics.clone(),
    };
    reply(conn, request, Response::Subscribed { topics }).await;
}

fn portal(id: &str, name: &str) -> NodeView {
    NodeView {
        id: NodeId::new(id),
        name: name.into(),
        protocol: "vless".into(),
        endpoint: format!("{id}.example.invalid:443"),
        source: Some(tp_contract::model::NodeSource::Manual),
        shareable: false,
        probe: None,
    }
}

async fn reply_nodes(conn: &mut tp_ipc::Connection, nodes: Vec<NodeView>) {
    let request = Request::ListNodes { source: None };
    reply(conn, request, Response::Nodes { nodes }).await;
}

async fn reply(conn: &mut tp_ipc::Connection, expected: Request, response: Response) {
    use tp_contract::protocol::{Frame, Outcome};
    let Frame::Request { id, request } = conn.next_frame().await.unwrap() else {
        panic!("expected request")
    };
    assert_eq!(request, expected);
    conn.send(Frame::response(id, Outcome::ok(response)))
        .await
        .unwrap();
}
