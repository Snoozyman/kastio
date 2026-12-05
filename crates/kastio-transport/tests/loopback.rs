// SPDX-License-Identifier: MIT OR Apache-2.0

//! A source and a sink over real WebSocket on localhost.

#![cfg(test)]

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{CloseReason, FEATURE_STATS, ReceiverReport, code};
use kastio_proto::{Config, Event, Flags, Role, SessionId, State, Token};
use kastio_transport::{Events, Handle, connect, listen, listen_on, random_nonce, uri};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(5);

fn config(role: Role, session: &SessionId, token: [u8; 32]) -> Config {
    Config {
        role,
        name: format!("{role:?}"),
        token: Token::from_bytes(token),
        session: session.clone(),
        nonce: random_nonce().unwrap(),
        capabilities: Capabilities {
            video: vec![VideoCapability {
                codec: "h264".into(),
                profile: Some("high".into()),
                level: None,
                max_width: 1920,
                max_height: 1080,
                max_fps: 30,
            }],
            audio: vec![AudioCapability {
                codec: "aac-lc".into(),
                rates: vec![48_000],
                channels: 2,
            }],
        },
        features: vec![FEATURE_STATS.into()],
        bitrate: BitrateLimits::default(),
        audio_bitrate: 128_000,
        target_delay_ms: 40,
    }
}

async fn next_matching(events: &mut Events, mut want: impl FnMut(&Event) -> bool) -> Event {
    timeout(WAIT, async {
        loop {
            let event = events.recv().await.expect("event channel open");
            if want(&event) {
                return event;
            }
        }
    })
    .await
    .expect("event arrives in time")
}

struct Pair {
    source: Handle,
    source_events: Events,
    sink: Handle,
    sink_events: Events,
}

async fn pair(sink_token: [u8; 32]) -> Pair {
    let session = SessionId::from_bytes([0x42; 16]);
    let (source, source_events) = listen(config(Role::Source, &session, [1; 32]), 0)
        .await
        .unwrap();
    let target = uri::build("127.0.0.1", source.local_port(), &session);
    let (sink, sink_events) = connect(&target, config(Role::Sink, &session, sink_token))
        .await
        .unwrap();
    Pair {
        source,
        source_events,
        sink,
        sink_events,
    }
}

async fn streaming() -> Pair {
    let mut p = pair([1; 32]).await;
    let Event::Select(select) =
        next_matching(&mut p.sink_events, |e| matches!(e, Event::Select(_))).await
    else {
        unreachable!()
    };
    p.sink.ready(select.select_id).unwrap();
    next_matching(&mut p.source_events, |e| {
        *e == Event::StateChanged(State::Streaming)
    })
    .await;
    p
}

#[tokio::test(flavor = "multi_thread")]
async fn source_and_sink_should_reach_streaming() {
    let p = streaming().await;
    assert_eq!(p.source.stats().frames_sent, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn frames_should_arrive_at_sink() {
    let mut p = streaming().await;
    let pts = kastio_transport::now().as_micros() as u64;
    p.source
        .send_frame(1, Flags::CONFIG, pts, b"sps-pps")
        .unwrap();
    p.source
        .send_frame(1, Flags::KEY, pts, &[7; 50_000])
        .unwrap();
    let event = next_matching(
        &mut p.sink_events,
        |e| matches!(e, Event::Frame { header, .. } if header.flags.contains(Flags::KEY)),
    )
    .await;
    let Event::Frame { payload, .. } = event else {
        unreachable!()
    };
    assert_eq!(payload, vec![7; 50_000]);
}

#[tokio::test(flavor = "multi_thread")]
async fn close_should_deliver_bye_to_sink() {
    let mut p = streaming().await;
    p.source.close(Some("done".into()));
    let event = next_matching(&mut p.sink_events, |e| matches!(e, Event::Closed(_))).await;
    assert_eq!(
        event,
        Event::Closed(CloseReason::PeerBye(Some("done".into())))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_token_should_close_with_1001() {
    let mut p = pair([2; 32]).await;
    let event = next_matching(&mut p.source_events, |e| matches!(e, Event::Closed(_))).await;
    let Event::Closed(CloseReason::LocalError(error) | CloseReason::PeerError(error)) = event
    else {
        panic!("expected an error close, got {event:?}");
    };
    assert_eq!(error.code, code::AUTH);
}

#[tokio::test(flavor = "multi_thread")]
async fn sink_dropping_should_close_source() {
    let mut p = streaming().await;
    drop(p.sink_events);
    p.sink.close(None);
    drop(p.sink);
    let event = next_matching(&mut p.source_events, |e| matches!(e, Event::Closed(_))).await;
    assert!(matches!(
        event,
        Event::Closed(CloseReason::PeerBye(_) | CloseReason::CarrierClosed)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn send_before_peer_should_be_refused() {
    let session = SessionId::from_bytes([0x42; 16]);
    let (source, _events) = listen(config(Role::Source, &session, [1; 32]), 0)
        .await
        .unwrap();
    assert_eq!(
        source.send_frame(1, Flags::KEY, 0, b"x"),
        Err(kastio_transport::HandleError::NotConnected)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn close_before_peer_should_stop_listening() {
    let session = SessionId::from_bytes([0x42; 16]);
    let (source, mut events) = listen(config(Role::Source, &session, [1; 32]), 0)
        .await
        .unwrap();
    source.close(None);
    let event = next_matching(&mut events, |e| matches!(e, Event::Closed(_))).await;
    assert_eq!(event, Event::Closed(CloseReason::LocalClose));
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_path_should_be_rejected() {
    let session = SessionId::from_bytes([0x42; 16]);
    let (source, _events) = listen(config(Role::Source, &session, [1; 32]), 0)
        .await
        .unwrap();
    let url = format!("ws://127.0.0.1:{}/other", source.local_port());
    assert!(tokio_tungstenite::connect_async(url).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_report_should_reach_source() {
    let mut p = streaming().await;
    p.sink
        .set_receiver_report(ReceiverReport {
            buffer_ms: 45,
            decode_ms: 3,
            latency_ms: 123,
        })
        .unwrap();
    let event = next_matching(
        &mut p.source_events,
        |e| matches!(e, Event::Stats(s) if s.latency_ms == 123),
    )
    .await;
    let Event::Stats(stats) = event else {
        unreachable!()
    };
    assert_eq!(stats.buffer_ms, 45);
}

#[tokio::test(flavor = "multi_thread")]
async fn reselect_should_reach_sink_as_new_select() {
    let mut p = streaming().await;
    let mut caps = config(Role::Source, &SessionId::from_bytes([0x42; 16]), [1; 32]).capabilities;
    caps.video[0].max_width = 1280;
    caps.video[0].max_height = 720;
    p.source.reselect(caps).unwrap();
    let event = next_matching(
        &mut p.sink_events,
        |e| matches!(e, Event::Select(s) if s.select_id == 2),
    )
    .await;
    let Event::Select(select) = event else {
        unreachable!()
    };
    p.sink.ready(select.select_id).unwrap();
}

/// The sink listens on loopback and the source dials, as over USB (usbmuxd
/// lets only the computer open connections to an iPad). With `probe`, a bare
/// TCP connection opens and closes first, as when the sender waits for its
/// port forward to come up.
/// lets only the computer open connections to an iPad).
async fn reversed_streaming(probe: bool) -> Pair {
    let session = SessionId::from_bytes([0x24; 16]);
    let (sink, mut sink_events) = listen_on(
        config(Role::Sink, &session, [3; 32]),
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .unwrap();
    if probe {
        let tcp = tokio::net::TcpStream::connect(sink.local_addr())
            .await
            .unwrap();
        drop(tcp);
    }
    let target = uri::build("127.0.0.1", sink.local_port(), &session);
    let (source, mut source_events) = connect(&target, config(Role::Source, &session, [3; 32]))
        .await
        .unwrap();
    let Event::Select(select) =
        next_matching(&mut sink_events, |e| matches!(e, Event::Select(_))).await
    else {
        unreachable!()
    };
    sink.ready(select.select_id).unwrap();
    next_matching(&mut source_events, |e| {
        *e == Event::StateChanged(State::Streaming)
    })
    .await;
    Pair {
        source,
        source_events,
        sink,
        sink_events,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn listening_sink_should_receive_frames_from_dialing_source() {
    let mut p = reversed_streaming(false).await;
    let pts = kastio_transport::now().as_micros() as u64;
    p.source
        .send_frame(1, Flags::CONFIG, pts, b"sps-pps")
        .unwrap();
    p.source.send_frame(1, Flags::KEY, pts, &[9; 1000]).unwrap();
    let event = next_matching(
        &mut p.sink_events,
        |e| matches!(e, Event::Frame { header, .. } if header.flags.contains(Flags::KEY)),
    )
    .await;
    let Event::Frame { payload, .. } = event else {
        unreachable!()
    };
    assert_eq!(payload, vec![9; 1000]);
}

#[tokio::test(flavor = "multi_thread")]
async fn listen_on_loopback_should_bind_only_loopback() {
    let session = SessionId::from_bytes([0x24; 16]);
    let (sink, _events) = listen_on(
        config(Role::Sink, &session, [3; 32]),
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .unwrap();
    assert_eq!(sink.local_addr().ip(), Ipv4Addr::LOCALHOST);
}

#[tokio::test(flavor = "multi_thread")]
async fn listening_sink_should_ignore_a_probe_and_serve_the_next_peer() {
    let mut p = reversed_streaming(true).await;
    let pts = kastio_transport::now().as_micros() as u64;
    p.source
        .send_frame(1, Flags::CONFIG, pts, b"sps-pps")
        .unwrap();
    next_matching(&mut p.sink_events, |e| matches!(e, Event::Frame { .. })).await;
}
