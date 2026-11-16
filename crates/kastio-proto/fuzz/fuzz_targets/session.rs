// SPDX-License-Identifier: MIT OR Apache-2.0

//! The full session input path: a source or sink core, optionally taken
//! through a valid handshake first, fed arbitrary messages, timer ticks and
//! app calls. It must never panic, whatever arrives.
//!
//! Input layout: one byte of options, then records of
//! `[op][len_hi][len_lo][len bytes]`.

#![no_main]

use std::time::Duration;

use kastio_proto::congestion::BitrateLimits;
use kastio_proto::control::{AudioCapability, VideoCapability};
use kastio_proto::negotiate::Capabilities;
use kastio_proto::{Config, Flags, Nonce, Role, Session, SessionId, Token};
use libfuzzer_sys::fuzz_target;

fn config(role: Role) -> Config {
    Config {
        role,
        name: "fuzz".into(),
        token: Token::from_bytes([9; 32]),
        session: SessionId::from_bytes([8; 16]),
        nonce: Nonce::from_bytes(if role == Role::Source { [1; 16] } else { [2; 16] }),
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
        features: vec!["stats".into()],
        bitrate: BitrateLimits::default(),
        audio_bitrate: 128_000,
        target_delay_ms: 40,
    }
}

/// Runs a real peer until both sides stream, so fuzzing starts deep.
fn handshaken(role: Role, now: Duration) -> Session {
    let mut me = Session::new(config(role), now);
    let mut peer = Session::new(config(role.peer()), now);
    for _ in 0..8 {
        while let Some(m) = me.poll_transmit(now) {
            peer.handle_input(&m, now);
        }
        while let Some(m) = peer.poll_transmit(now) {
            me.handle_input(&m, now);
        }
        let sink = if role == Role::Sink { &mut me } else { &mut peer };
        let _ = sink.ready(1, now);
    }
    while me.poll_event().is_some() {}
    me
}

fuzz_target!(|data: &[u8]| {
    let Some((&options, mut rest)) = data.split_first() else {
        return;
    };
    let role = if options & 1 == 0 { Role::Source } else { Role::Sink };
    let mut now = Duration::from_secs(1);
    let mut session = if options & 2 == 0 {
        Session::new(config(role), now)
    } else {
        handshaken(role, now)
    };
    while let [op, hi, lo, tail @ ..] = rest {
        let len = usize::from(u16::from_be_bytes([*hi, *lo])).min(tail.len());
        let (body, next) = tail.split_at(len);
        rest = next;
        match op % 6 {
            0 | 1 => session.handle_input(body, now),
            2 => {
                now += Duration::from_millis(u64::from(*hi));
                session.handle_timeout(now);
            }
            3 => {
                let flags = Flags::from_bits(*lo);
                let _ = session.send_frame(*hi % 4, flags, u64::from(*lo), body, now);
            }
            4 => while session.poll_transmit(now).is_some() {},
            _ => {
                let _ = session.ready(u64::from(*lo), now);
            }
        }
        while session.poll_event().is_some() {}
        let _ = session.poll_timeout();
        let _ = session.stats(now);
    }
});
