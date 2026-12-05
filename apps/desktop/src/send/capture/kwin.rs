// SPDX-License-Identifier: GPL-3.0-or-later

//! A virtual display of a chosen size on KDE Plasma, through KWin's
//! `zkde_screencast_unstable_v1` Wayland protocol: KWin adds an output, shown
//! in the display settings, and streams it to a PipeWire node. Unlike the
//! portal's virtual source it asks nothing and takes a size up front. KWin
//! resizes the display to the size the capture negotiates, so the capture
//! must ask for the same size.
//!
//! The protocol comes from `wayland-protocols-plasma` (MIT; the protocol
//! XML is KDE's, LGPL-2.1-or-later). It is bound at version 3, as KWin then
//! still reports the PipeWire node id in `created`; version 6 replaces that
//! with an object serial.

use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols_plasma::screencast::v1::client::zkde_screencast_stream_unstable_v1::{
    self as stream, ZkdeScreencastStreamUnstableV1,
};
use wayland_protocols_plasma::screencast::v1::client::zkde_screencast_unstable_v1::{
    Pointer, ZkdeScreencastUnstableV1,
};

/// `stream_virtual_output` arrived in version 2.
const MIN_VERSION: u32 = 2;
/// The newest version that still sends `created` with a node id.
const MAX_VERSION: u32 = 3;
/// How long KWin gets to create the output.
const CREATE_WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct State {
    node: Option<u32>,
    failed: Option<String>,
    closed: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore ZkdeScreencastUnstableV1);

impl Dispatch<ZkdeScreencastStreamUnstableV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZkdeScreencastStreamUnstableV1,
        event: stream::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            stream::Event::Created { node } => state.node = Some(node),
            stream::Event::Failed { error } => state.failed = Some(error),
            stream::Event::Closed => state.closed = true,
            _ => {}
        }
    }
}

/// A KWin virtual output; KWin removes it when this is dropped.
pub struct VirtualOutput {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    stream: ZkdeScreencastStreamUnstableV1,
    screencast: ZkdeScreencastUnstableV1,
    /// The PipeWire node that carries the output's picture.
    pub node: u32,
}

impl VirtualOutput {
    /// Whether this session's compositor offers the protocol (KWin only).
    #[must_use]
    pub fn available() -> bool {
        let Ok(connection) = Connection::connect_to_env() else {
            return false;
        };
        let Ok((globals, _queue)) = registry_queue_init::<State>(&connection) else {
            return false;
        };
        globals.contents().with_list(|list| {
            list.iter()
                .any(|g| g.interface == "zkde_screencast_unstable_v1" && g.version >= MIN_VERSION)
        })
    }

    /// Adds an output named `name` of `width` x `height` pixels, with the
    /// cursor drawn into the stream. It asks for scale 1; Plasma may show it
    /// at another scale, which changes the layout but not the pixels sent.
    ///
    /// # Errors
    ///
    /// Returns a message if there is no Wayland session, KWin lacks the
    /// protocol or refuses, or it does not answer in time.
    pub fn create(name: &str, width: u32, height: u32) -> Result<Self, String> {
        let connection =
            Connection::connect_to_env().map_err(|e| format!("no Wayland session: {e}"))?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection)
            .map_err(|e| format!("Wayland registry: {e}"))?;
        let handle = queue.handle();
        let screencast: ZkdeScreencastUnstableV1 = globals
            .bind(&handle, MIN_VERSION..=MAX_VERSION, ())
            .map_err(|_| "the compositor cannot add a sized display (KDE Plasma only)")?;
        let width = i32::try_from(width).map_err(|_| "display too wide")?;
        let height = i32::try_from(height).map_err(|_| "display too tall")?;
        let stream = screencast.stream_virtual_output(
            name.to_owned(),
            width,
            height,
            1.0,
            Pointer::Embedded.into(),
            &handle,
            (),
        );
        let mut state = State::default();
        let deadline = Instant::now() + CREATE_WAIT;
        let node = loop {
            queue
                .roundtrip(&mut state)
                .map_err(|e| format!("Wayland: {e}"))?;
            if let Some(node) = state.node {
                break node;
            }
            if let Some(error) = state.failed.take() {
                return Err(format!("KWin refused the display: {error}"));
            }
            if state.closed || Instant::now() >= deadline {
                return Err("KWin did not create the display".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        Ok(Self {
            connection,
            queue,
            state,
            stream,
            screencast,
            node,
        })
    }
}

impl Drop for VirtualOutput {
    fn drop(&mut self) {
        self.stream.close();
        self.screencast.destroy();
        let _ = self.queue.roundtrip(&mut self.state);
        let _ = self.connection.flush();
    }
}
