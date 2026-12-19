// SPDX-License-Identifier: GPL-3.0-or-later

//! KDE Plasma screen streams through KWin's `zkde_screencast_unstable_v1`
//! Wayland protocol, without the portal and without asking:
//!
//! - [`VirtualOutput`]: a display of a chosen size that KWin adds, shown in
//!   the display settings, and streams to a PipeWire node. KWin resizes the
//!   display to the size the capture negotiates, so the capture must ask for
//!   the same size.
//! - [`OutputStream`]: a display that already exists, found by its name,
//!   such as the one a cast added; this is how a monitor shows what the TV
//!   shows. Checked on KWin 6.8 (2026-12-09): it streams a display another
//!   client added, with no prompt.
//!
//! The protocol comes from `wayland-protocols-plasma` (MIT; the protocol
//! XML is KDE's, LGPL-2.1-or-later). It is bound at version 3, as KWin then
//! still reports the PipeWire node id in `created`; version 6 replaces that
//! with an object serial.

use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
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
/// `wl_output.name` arrived in version 4.
const OUTPUT_NAME_VERSION: u32 = 4;

/// A display KWin announced: its name and current mode, once sent.
struct Output {
    proxy: wl_output::WlOutput,
    name: Option<String>,
    size: Option<(i32, i32)>,
}

#[derive(Default)]
struct State {
    node: Option<u32>,
    failed: Option<String>,
    closed: bool,
    outputs: Vec<Output>,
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

impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &wl_output::WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.iter_mut().find(|o| &o.proxy == proxy) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name = Some(name),
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => output.size = Some((width, height)),
            _ => {}
        }
    }
}

/// One KWin stream and the connection that keeps it open; KWin ends the
/// stream (and removes a display it added for it) when this is dropped.
struct Stream {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    stream: ZkdeScreencastStreamUnstableV1,
    screencast: ZkdeScreencastUnstableV1,
}

impl Stream {
    /// Waits for KWin to answer the stream request: the PipeWire node, or
    /// why not. `what` names the display in the messages.
    fn wait_for_node(&mut self, what: &str) -> Result<u32, String> {
        let deadline = Instant::now() + CREATE_WAIT;
        loop {
            self.queue
                .roundtrip(&mut self.state)
                .map_err(|e| format!("Wayland: {e}"))?;
            if let Some(node) = self.state.node {
                return Ok(node);
            }
            if let Some(error) = self.state.failed.take() {
                return Err(format!("KWin refused to stream {what}: {error}"));
            }
            if self.state.closed || Instant::now() >= deadline {
                return Err(format!("KWin did not stream {what}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stream.close();
        self.screencast.destroy();
        let _ = self.queue.roundtrip(&mut self.state);
        let _ = self.connection.flush();
    }
}

/// Connects and binds the screencast protocol.
fn connect() -> Result<
    (
        Connection,
        wayland_client::globals::GlobalList,
        EventQueue<State>,
        ZkdeScreencastUnstableV1,
    ),
    String,
> {
    let connection =
        Connection::connect_to_env().map_err(|e| format!("no Wayland session: {e}"))?;
    let (globals, queue) =
        registry_queue_init::<State>(&connection).map_err(|e| format!("Wayland registry: {e}"))?;
    let screencast: ZkdeScreencastUnstableV1 = globals
        .bind(&queue.handle(), MIN_VERSION..=MAX_VERSION, ())
        .map_err(|_| "the compositor cannot stream a display by itself (KDE Plasma only)")?;
    Ok((connection, globals, queue, screencast))
}

/// A KWin virtual output; KWin removes it when this is dropped.
pub struct VirtualOutput {
    _stream: Stream,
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
    /// KWin lists it as `Virtual-<name>`.
    ///
    /// # Errors
    ///
    /// Returns a message if there is no Wayland session, KWin lacks the
    /// protocol or refuses, or it does not answer in time.
    pub fn create(name: &str, width: u32, height: u32) -> Result<Self, String> {
        let (connection, _globals, queue, screencast) = connect()?;
        let width = i32::try_from(width).map_err(|_| "display too wide")?;
        let height = i32::try_from(height).map_err(|_| "display too tall")?;
        let stream = screencast.stream_virtual_output(
            name.to_owned(),
            width,
            height,
            1.0,
            Pointer::Embedded.into(),
            &queue.handle(),
            (),
        );
        let mut stream = Stream {
            connection,
            queue,
            state: State::default(),
            stream,
            screencast,
        };
        let node = stream.wait_for_node("the added display")?;
        Ok(Self {
            _stream: stream,
            node,
        })
    }
}

/// A stream of a display that already exists; dropping it ends the stream
/// and leaves the display alone.
pub struct OutputStream {
    _stream: Stream,
    /// The PipeWire node that carries the display's picture.
    pub node: u32,
    /// The display's size in pixels, from its current mode.
    pub size: (u32, u32),
}

impl OutputStream {
    /// Streams the display KWin names `name` (as `kscreen-doctor -o` lists
    /// it), with the cursor drawn in. `Ok(None)` when there is no such
    /// display.
    ///
    /// # Errors
    ///
    /// Returns a message if there is no Wayland session, KWin lacks the
    /// protocol or refuses, or it does not answer in time.
    pub fn open(name: &str) -> Result<Option<Self>, String> {
        let (connection, globals, mut queue, screencast) = connect()?;
        let handle = queue.handle();
        let mut state = State::default();
        let announced: Vec<(u32, u32)> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == "wl_output" && g.version >= OUTPUT_NAME_VERSION)
                .map(|g| (g.name, g.version))
                .collect()
        });
        for (global, version) in announced {
            let proxy = globals.registry().bind::<wl_output::WlOutput, _, _>(
                global,
                version.min(OUTPUT_NAME_VERSION),
                &handle,
                (),
            );
            state.outputs.push(Output {
                proxy,
                name: None,
                size: None,
            });
        }
        // The first roundtrip sends the binds, the second their events.
        for _ in 0..2 {
            queue
                .roundtrip(&mut state)
                .map_err(|e| format!("Wayland: {e}"))?;
        }
        let Some(found) = state
            .outputs
            .iter()
            .position(|o| o.name.as_deref() == Some(name))
        else {
            return Ok(None);
        };
        let found = &state.outputs[found];
        let size = found
            .size
            .and_then(|(w, h)| Some((u32::try_from(w).ok()?, u32::try_from(h).ok()?)))
            .ok_or_else(|| format!("{name} reported no size"))?;
        let stream = screencast.stream_output(&found.proxy, Pointer::Embedded.into(), &handle, ());
        let mut stream = Stream {
            connection,
            queue,
            state,
            stream,
            screencast,
        };
        let node = stream.wait_for_node(name)?;
        Ok(Some(Self {
            _stream: stream,
            node,
            size,
        }))
    }
}
