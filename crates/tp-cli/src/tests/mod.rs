use super::*;
use clap::Parser;
use tp_contract::model::{NodeId, NodeView};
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

async fn handshake(server: &tp_ipc::Server, capabilities: Vec<Capability>) -> tp_ipc::Connection {
    use tp_contract::model::DaemonHello;
    use tp_contract::protocol::{Frame, Outcome};

    let mut conn = server.accept().await.unwrap();
    let Frame::Request {
        id,
        request: Request::Hello { .. },
    } = conn.next_frame().await.unwrap()
    else {
        panic!("expected hello")
    };
    let hello = DaemonHello {
        daemon_version: "test".into(),
        protocol_version: tp_contract::PROTOCOL_VERSION,
        capabilities,
        pid: 1,
        started_at_ms: 1,
        diagnostics: None,
    };
    conn.send(Frame::response(id, Outcome::ok(Response::Hello(hello))))
        .await
        .unwrap();
    conn
}

async fn subscription(conn: &mut tp_ipc::Connection) -> Vec<Topic> {
    use tp_contract::protocol::{Frame, Outcome};

    let Frame::Request {
        id,
        request: Request::Subscribe { topics },
    } = conn.next_frame().await.unwrap()
    else {
        panic!("expected subscribe")
    };
    let reply = Response::Subscribed {
        topics: topics.clone(),
    };
    conn.send(Frame::response(id, Outcome::ok(reply)))
        .await
        .unwrap();
    topics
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
