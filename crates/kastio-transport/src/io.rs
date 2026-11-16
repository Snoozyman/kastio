// SPDX-License-Identifier: MIT OR Apache-2.0

//! Socket setup and the loop that drives one session.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use kastio_proto::session::CloseReason;
use kastio_proto::{Config, Event, Session};
use socket2::SockRef;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Bytes, Message};

use crate::uri::Target;
use crate::{Inner, PATH, SEND_BUFFER, SUBPROTOCOL, TransportError, now};

const PROTOCOL_HEADER: &str = "Sec-WebSocket-Protocol";

/// How long the writer may take to flush `bye` before the socket closes.
const CLOSE_GRACE: Duration = Duration::from_secs(1);

type Ws = WebSocketStream<TcpStream>;

fn ws_config() -> WebSocketConfig {
    let mut config = WebSocketConfig::default();
    // No hidden write buffer: each message goes to the socket at once.
    config.write_buffer_size = 0;
    config.max_message_size = Some(kastio_proto::MAX_MESSAGE_LEN);
    config.max_frame_size = Some(kastio_proto::MAX_MESSAGE_LEN);
    config
}

fn tune(tcp: &TcpStream) -> std::io::Result<()> {
    tcp.set_nodelay(true)?;
    SockRef::from(tcp).set_send_buffer_size(SEND_BUFFER)
}

fn offers_subprotocol(request: &Request) -> bool {
    request
        .headers()
        .get_all(PROTOCOL_HEADER)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|p| p.trim() == SUBPROTOCOL)
}

fn reject(status: StatusCode) -> ErrorResponse {
    let mut response = ErrorResponse::new(None);
    *response.status_mut() = status;
    response
}

/// Accepts only `/cast/v1` with subprotocol `cast.v1`, and agrees to it.
#[expect(
    clippy::result_large_err,
    reason = "tungstenite's Callback trait fixes the ErrorResponse type"
)]
fn check_request(request: &Request, mut response: Response) -> Result<Response, ErrorResponse> {
    if request.uri().path() != PATH {
        return Err(reject(StatusCode::NOT_FOUND));
    }
    if !offers_subprotocol(request) {
        return Err(reject(StatusCode::BAD_REQUEST));
    }
    response
        .headers_mut()
        .insert(PROTOCOL_HEADER, HeaderValue::from_static(SUBPROTOCOL));
    Ok(response)
}

/// Accepts connections until one completes a `cast.v1` handshake, then runs
/// the session on it.
pub(crate) async fn serve(
    listener: TcpListener,
    config: Config,
    inner: Arc<Inner>,
    events: mpsc::UnboundedSender<Event>,
) {
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            () = inner.wake.notified() => {
                if inner.lock().stop {
                    let _ = events.send(Event::Closed(CloseReason::LocalClose));
                    return;
                }
                continue;
            }
        };
        let Ok((tcp, _)) = accepted else { continue };
        if tune(&tcp).is_err() {
            continue;
        }
        let Ok(ws) =
            tokio_tungstenite::accept_hdr_async_with_config(tcp, check_request, Some(ws_config()))
                .await
        else {
            continue;
        };
        inner.lock().session = Some(Session::new(config, now()));
        return run(ws, inner, events).await;
    }
}

/// Opens the WebSocket on a connected socket.
pub(crate) async fn client_handshake(
    tcp: TcpStream,
    target: &Target,
) -> Result<Ws, TransportError> {
    tune(&tcp)?;
    let url = format!("ws://{}:{}{PATH}", target.host, target.port);
    let mut request = url.into_client_request().map_err(Box::new)?;
    request
        .headers_mut()
        .insert(PROTOCOL_HEADER, HeaderValue::from_static(SUBPROTOCOL));
    let (ws, response) =
        tokio_tungstenite::client_async_with_config(request, tcp, Some(ws_config()))
            .await
            .map_err(Box::new)?;
    let agreed = response
        .headers()
        .get(PROTOCOL_HEADER)
        .is_some_and(|v| v.as_bytes() == SUBPROTOCOL.as_bytes());
    if !agreed {
        return Err(TransportError::Subprotocol);
    }
    Ok(ws)
}

/// Drives the session until it is over and everything has been sent.
pub(crate) async fn run(ws: Ws, inner: Arc<Inner>, events: mpsc::UnboundedSender<Event>) {
    let (mut ws_tx, mut ws_rx) = ws.split();
    // Capacity 1: the core keeps the backlog, where congestion control sees it.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(1);
    let writer = tokio::spawn(async move {
        while let Some(bytes) = out_rx.recv().await {
            if ws_tx
                .send(Message::Binary(Bytes::from(bytes)))
                .await
                .is_err()
            {
                return;
            }
        }
        let _ = ws_tx.close().await;
    });

    loop {
        let (deadline, want_write, finished) = {
            let mut shared = inner.lock();
            let Some(session) = shared.session.as_mut() else {
                break;
            };
            while let Some(event) = session.poll_event() {
                let _ = events.send(event);
            }
            (
                session.poll_timeout(),
                session.has_transmit(),
                session.is_finished(),
            )
        };
        if finished {
            break;
        }
        let sleep = deadline.map(|d| d.saturating_sub(now()));
        tokio::select! {
            biased;
            permit = out_tx.reserve(), if want_write => match permit {
                Ok(permit) => {
                    let message = inner.lock().session.as_mut().and_then(|s| s.poll_transmit(now()));
                    if let Some(bytes) = message {
                        permit.send(bytes);
                    }
                }
                Err(_) => carrier_closed(&inner),
            },
            message = ws_rx.next() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if let Some(s) = inner.lock().session.as_mut() {
                        s.handle_input(&bytes, now());
                    }
                }
                // Text frames are never used; an empty input is error 1003.
                Some(Ok(Message::Text(_))) => {
                    if let Some(s) = inner.lock().session.as_mut() {
                        s.handle_input(&[], now());
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => carrier_closed(&inner),
                Some(Ok(_)) => {}
            },
            () = sleep_for(sleep) => {
                if let Some(s) = inner.lock().session.as_mut() {
                    s.handle_timeout(now());
                }
            }
            () = inner.wake.notified() => {}
        }
    }
    drop(out_tx);
    let _ = tokio::time::timeout(CLOSE_GRACE, writer).await;
}

fn carrier_closed(inner: &Inner) {
    if let Some(session) = inner.lock().session.as_mut() {
        session.carrier_closed();
    }
}

async fn sleep_for(duration: Option<Duration>) {
    match duration {
        Some(d) => tokio::time::sleep(d).await,
        None => std::future::pending().await,
    }
}
