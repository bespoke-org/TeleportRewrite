//! Shared Unix request loop for authenticated helper connections.

mod dispatch;

use std::os::fd::AsFd;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::task::block_in_place;
use tp_contract::error::{bad_request, ErrorBody, ErrorCode};
use tp_contract::MAX_FRAME_BYTES;
use tp_helperproto::{Request, Response, SessionRef};

pub use dispatch::State;

/// The platform listener must authenticate the peer before handing over its socket.
/// Run on a multithreaded runtime so synchronous network commands can yield the worker.
pub async fn serve_authorized(stream: UnixStream, state: &State) -> Result<(), ErrorBody> {
    let mut created = None;
    let result = serve_requests(stream, &mut created, |request| {
        dispatch::dispatch(state, request)
    })
    .await;
    if let Some(session) = created {
        block_in_place(|| state.discard_unclaimed(&session))?;
    }
    result
}

async fn serve_requests(
    mut stream: UnixStream,
    created: &mut Option<SessionRef>,
    dispatch: impl Fn(Request) -> Result<dispatch::Outcome, ErrorBody>,
) -> Result<(), ErrorBody> {
    loop {
        let request = match read_request(&mut stream).await {
            Ok(request) => request,
            Err(error) => {
                // I/O errors end the connection. A malformed frame produces a protocol error
                // response before closing.
                if error.code == ErrorCode::Io {
                    tracing::debug!(error = %error, "Peer disconnected");
                } else {
                    tracing::warn!(error = %error, "Invalid helper frame. Closing connection.");
                    let _ = write_response(&mut stream, &Response::Error { error }).await;
                }
                return Ok(());
            }
        };

        match block_in_place(|| dispatch(request)) {
            Ok(outcome) => {
                // Remember it before writing: the daemon may never receive the TunUp reply.
                if let Response::TunUp { session } = &outcome.response {
                    *created = Some(session.clone());
                }
                // Send the response frame before its descriptor.
                write_response(&mut stream, &outcome.response).await?;
                if let Some(fd) = outcome.fd {
                    tp_helperproto::send_fd(stream.as_fd(), fd.as_fd()).map_err(|e| {
                        io_error("Could not send TUN descriptor with sendmsg(SCM_RIGHTS)", e)
                    })?;
                }
            }
            Err(error) => {
                // Return a structured error on command failure and keep the connection open for the
                // next request.
                tracing::warn!(error = %error, "Command rejected");
                write_response(&mut stream, &Response::Error { error }).await?;
            }
        }
    }
}

// Cancelling this loop drops the socket. No other task can resume a partial read.
async fn read_request(stream: &mut UnixStream) -> Result<Request, ErrorBody> {
    let mut header = [0; 4];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|e| io_error("Socket read failed", e))?;
    let declared = u32::from_be_bytes(header);
    if declared > MAX_FRAME_BYTES {
        return Err(bad_request(format!(
            "Frame declares {declared} bytes, exceeding the {MAX_FRAME_BYTES}-byte limit. Fragmentation is unsupported."
        )));
    }
    let mut frame = vec![0; 4 + declared as usize];
    frame[..4].copy_from_slice(&header);
    stream
        .read_exact(&mut frame[4..])
        .await
        .map_err(|e| io_error("Socket read failed", e))?;
    tp_helperproto::decode_request(&frame)
}

/// Also used by the platform listener to reject an unauthorized peer.
pub async fn write_response(writer: &mut UnixStream, response: &Response) -> Result<(), ErrorBody> {
    let bytes = tp_helperproto::encode_response(response)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| io_error("Frame write failed", e))?;
    writer
        .flush()
        .await
        .map_err(|e| io_error("Frame flush failed", e))
}

fn io_error(what: impl std::fmt::Display, error: std::io::Error) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn split_and_consecutive_requests_keep_their_boundaries() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let state = State::new(tp_helperproto::AppBundle::startup().unwrap().0);
        let serve = serve_authorized(server, &state);
        let send = async {
            let frame = tp_helperproto::encode_request(&Request::Status).unwrap();
            for chunk in [&frame[..2], &frame[2..6], &frame[6..], &frame] {
                client.write_all(chunk).await.unwrap();
                tokio::task::yield_now().await;
            }
            client.shutdown().await.unwrap();
            let mut replies = Vec::new();
            client.read_to_end(&mut replies).await.unwrap();
            assert_eq!(
                replies,
                tp_helperproto::encode_response(&Response::Status {
                    version: tp_helperproto::HELPER_PROTOCOL_VERSION,
                    active_session: None
                })
                .unwrap()
                .repeat(2)
            );
        };
        let (result, ()) = tokio::join!(serve, send);
        result.unwrap();
    }

    #[tokio::test]
    async fn incomplete_requests_close_silently_and_invalid_frames_get_one_error() {
        for (frame, incomplete) in [
            (vec![0, 0], true),
            (vec![0, 0, 0, 2, b'{'], true),
            (vec![0, 0, 0, 1, b'{'], false),
            ((MAX_FRAME_BYTES + 1).to_be_bytes().to_vec(), false),
        ] {
            let (mut client, server) = UnixStream::pair().unwrap();
            client.write_all(&frame).await.unwrap();
            client.shutdown().await.unwrap();
            serve_requests(server, &mut None, |_| panic!("unexpected dispatch"))
                .await
                .unwrap();
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).await.unwrap();
            if incomplete {
                assert!(reply.is_empty());
            } else {
                let Response::Error { error } = tp_helperproto::decode_response(&reply).unwrap()
                else {
                    panic!("expected invalid request")
                };
                assert_eq!(error.code, ErrorCode::InvalidRequest);
            }
        }
    }

    /// A failed reply must still leave the connection handler the session ID it needs for cleanup.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn lost_tun_up_reply_keeps_session_for_cleanup() {
        let session = SessionRef {
            id: "session".into(),
            interface: "utun4".into(),
        };
        let args = tp_helperproto::TunUpArgs {
            physical: tp_contract::model::PhysicalUplink {
                interface: "en0".into(),
                ipv4: Some([192, 0, 2, 1].into()),
                ipv6: None,
            },
            addresses: vec![],
            mtu: 1420,
            bypass_routes: vec![],
            default_routes: vec![],
            dns_servers: vec![],
        };
        let request = Request::TunUp { args, owner: None };
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .write_all(&tp_helperproto::encode_request(&request).unwrap())
            .await
            .unwrap();
        drop(client);

        let mut created = None;
        let _ = serve_requests(server, &mut created, |received| {
            assert_eq!(received, request);
            Ok(dispatch::Outcome {
                response: Response::TunUp {
                    session: session.clone(),
                },
                fd: None,
            })
        })
        .await;
        assert_eq!(created, Some(session));
    }
}
