// SPDX-License-Identifier: MIT OR Apache-2.0

//! Phase 2 gate: two cores complete a full session through the in-memory
//! link, including a congestion drop.

#![cfg(test)]

use std::time::Duration;

use kastio_netsim::{LinkConfig, Sim, Trace};
use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::session::{CloseReason, FEATURE_STATS};
use kastio_proto::{Config, Nonce, Role, SessionId, Token};

const MS: fn(u64) -> Duration = Duration::from_millis;

const CONGESTED_FROM: Duration = Duration::from_secs(5);
const CONGESTED_UNTIL: Duration = Duration::from_secs(10);
const STOP_AT: Duration = Duration::from_secs(15);

fn config(role: Role) -> Config {
    Config {
        role,
        name: format!("{role:?}"),
        token: Token::from_bytes([3; 32]),
        session: SessionId::from_bytes([4; 16]),
        nonce: Nonce::from_bytes(if role == Role::Source {
            [5; 16]
        } else {
            [6; 16]
        }),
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

/// 5 s of good Wi-Fi, 5 s squeezed to 2 Mbit/s with 1% loss, 5 s of
/// recovery, then the source stops.
fn run() -> (Trace, u64) {
    let wifi = LinkConfig::default();
    let squeezed = LinkConfig {
        bandwidth_bps: 2_000_000,
        loss: 0.01,
        ..wifi
    };
    let mut sim = Sim::new(config(Role::Source), config(Role::Sink), wifi, wifi);
    sim.run_until(CONGESTED_FROM);
    sim.up.set_config(squeezed);
    sim.run_until(CONGESTED_UNTIL);
    sim.up.set_config(wifi);
    sim.run_until(STOP_AT);
    sim.source.close(Some("user stopped".into()));
    sim.run_until(STOP_AT + MS(1000));
    let dropped = sim.source_stats().frames_dropped;
    (sim.trace, dropped)
}

fn congested(t: Duration) -> bool {
    (CONGESTED_FROM..CONGESTED_UNTIL).contains(&t)
}

#[test]
fn first_video_frame_should_arrive_within_1_s() {
    let (trace, _) = run();
    let first = trace.video_frames.first().map(|(t, _)| *t);
    assert!(
        first.is_some_and(|t| t < MS(1000)),
        "first frame at {first:?}"
    );
}

#[test]
fn congestion_should_drop_video_frames() {
    let (_, dropped) = run();
    assert!(dropped > 0, "no frames dropped");
}

#[test]
fn congestion_should_request_keyframe() {
    let (trace, _) = run();
    assert!(trace.keyframe_requests.iter().any(|t| congested(*t)));
}

#[test]
fn picture_should_return_within_500_ms_of_each_drop() {
    let (trace, _) = run();
    for &request in trace.keyframe_requests.iter().filter(|t| congested(**t)) {
        let back = trace
            .video_frames
            .iter()
            .find(|(t, key)| *key && *t > request)
            .map(|(t, _)| *t - request);
        assert!(
            back.is_some_and(|d| d <= MS(500)),
            "keyframe requested at {request:?}, picture back after {back:?}"
        );
    }
}

#[test]
fn bitrate_should_fall_below_link_capacity_when_squeezed() {
    let (trace, _) = run();
    let lowest = trace
        .bitrates
        .iter()
        .filter(|(t, _)| congested(*t))
        .map(|(_, b)| *b)
        .min();
    assert!(lowest.is_some_and(|b| b < 2_000_000), "lowest {lowest:?}");
}

#[test]
fn bitrate_should_climb_again_after_recovery() {
    let (trace, _) = run();
    let at_recovery = trace
        .bitrates
        .iter()
        .take_while(|(t, _)| *t < CONGESTED_UNTIL)
        .last()
        .map(|(_, b)| *b);
    let at_end = trace.bitrates.last().map(|(_, b)| *b);
    assert!(at_end > at_recovery, "{at_recovery:?} -> {at_end:?}");
}

#[test]
fn audio_should_not_be_dropped() {
    let (trace, _) = run();
    // Only frames still queued when the source closed may be missing.
    let missing = trace.audio_sent - trace.audio_frames;
    assert!(
        missing <= 5,
        "{missing} of {} audio frames missing",
        trace.audio_sent
    );
}

#[test]
fn source_should_close_locally() {
    let (trace, _) = run();
    assert_eq!(trace.source_closed, Some(CloseReason::LocalClose));
}

#[test]
fn sink_should_see_bye_with_reason() {
    let (trace, _) = run();
    assert_eq!(
        trace.sink_closed,
        Some(CloseReason::PeerBye(Some("user stopped".into())))
    );
}

#[test]
fn video_should_keep_flowing_after_recovery() {
    let (trace, _) = run();
    let after = trace
        .video_frames
        .iter()
        .filter(|(t, _)| (CONGESTED_UNTIL + MS(1000)..STOP_AT).contains(t))
        .count();
    // 4 s at 30 fps is 120 frames.
    assert!(after >= 110, "{after} frames in the last 4 s");
}
