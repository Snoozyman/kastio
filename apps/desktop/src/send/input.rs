// SPDX-License-Identifier: GPL-3.0-or-later

//! Replays the sink's pointer events (spec: "Input back-channel") on the
//! screen the cast shows. On KDE Plasma it goes through KWin's
//! `org_kde_kwin_fake_input`, which moves the pointer to absolute places in
//! the desktop's logical coordinates; the shared screen's place and size
//! come from `xdg-output`, or from the portal for a mirrored screen.
//! Elsewhere there is no replay yet, and the source does not offer input.
//!
//! The Wayland work runs on a thread of its own; [`Replayer::replay`] only
//! queues the event.

use kastio_proto::Pointer;
#[cfg(any(target_os = "linux", test))]
use kastio_proto::{Button, PointerKind};

use super::capture::ScreenArea;

#[cfg(any(target_os = "linux", test))]
/// A rectangle in the desktop's logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[cfg(any(target_os = "linux", test))]
/// What to do on the desktop for one pointer event, after moving the
/// pointer to `at`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Step {
    at: (f64, f64),
    action: Action,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Move,
    /// A Linux input button code and whether it went down.
    Button(u32, bool),
    /// Logical pixels, positive moving the view right and down.
    Scroll(f64, f64),
}

#[cfg(any(target_os = "linux", test))]
/// Linux input event codes (`linux/input-event-codes.h`).
const BTN_LEFT: u32 = 0x110;
#[cfg(any(target_os = "linux", test))]
const BTN_RIGHT: u32 = 0x111;
#[cfg(any(target_os = "linux", test))]
const BTN_MIDDLE: u32 = 0x112;

#[cfg(any(target_os = "linux", test))]
const fn button_code(button: Button) -> u32 {
    match button {
        Button::Primary => BTN_LEFT,
        Button::Secondary => BTN_RIGHT,
        Button::Middle => BTN_MIDDLE,
    }
}

#[cfg(any(target_os = "linux", test))]
/// Where `pointer` lands in `area`, and what it does there. `picture` is the
/// size of the picture the sink shows, which scroll distances are measured in.
fn step(pointer: &Pointer, area: Rect, picture: (u32, u32)) -> Step {
    // The middle of the position's 1/65536 slot, so 0 and 65535 stay inside.
    let along = |v: u16, start: f64, size: f64| start + (f64::from(v) + 0.5) / 65536.0 * size;
    let at = (
        along(pointer.x, area.x, area.width),
        along(pointer.y, area.y, area.height),
    );
    let action = match pointer.kind {
        PointerKind::Move => Action::Move,
        PointerKind::Press(b) => Action::Button(button_code(b), true),
        PointerKind::Release(b) => Action::Button(button_code(b), false),
        PointerKind::Scroll { dx, dy } => {
            let scale = |d: i16, logical: f64, pixels: u32| {
                f64::from(d) * logical / f64::from(pixels.max(1))
            };
            Action::Scroll(
                scale(dx, area.width, picture.0),
                scale(dy, area.height, picture.1),
            )
        }
    };
    Step { at, action }
}

/// Whether this desktop can replay input; the source offers `input` only then.
#[must_use]
pub fn available() -> bool {
    #[cfg(target_os = "linux")]
    {
        kwin::available()
    }
    #[cfg(not(target_os = "linux"))]
    false
}

/// One queued event and the size of the picture the sink shows.
type Queued = (Pointer, (u32, u32));

/// Replays pointer events on one screen until dropped.
#[cfg_attr(
    not(target_os = "linux"),
    expect(dead_code, reason = "only Linux replays input yet")
)]
pub struct Replayer {
    events: std::sync::mpsc::Sender<Queued>,
}

impl Replayer {
    /// Starts replaying on `area`.
    ///
    /// # Errors
    ///
    /// Returns a message if this desktop cannot replay input.
    pub fn start(area: ScreenArea) -> Result<Self, String> {
        #[cfg(target_os = "linux")]
        {
            kwin::start(area).map(|events| Self { events })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = area;
            Err("this desktop cannot replay input yet".into())
        }
    }

    /// Queues one event from a sink showing a picture of `picture` pixels.
    pub fn replay(&self, pointer: Pointer, picture: (u32, u32)) {
        let _ = self.events.send((pointer, picture));
    }
}

#[cfg(target_os = "linux")]
mod kwin {
    use std::collections::HashMap;
    use std::sync::mpsc::{Receiver, Sender, channel};

    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_output, wl_registry};
    use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
    use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
    use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
    use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;

    use super::{Action, Queued, Rect, ScreenArea, step};

    /// `pointer_motion_absolute` arrived in version 3.
    const MIN_VERSION: u32 = 3;
    /// The newest version `wayland-protocols-plasma` describes.
    const MAX_VERSION: u32 = 5;
    const INTERFACE: &str = "org_kde_kwin_fake_input";

    /// What `xdg-output` says about one output.
    #[derive(Debug, Default, Clone)]
    struct Output {
        name: String,
        description: String,
        position: (i32, i32),
        size: (i32, i32),
    }

    #[derive(Default)]
    struct State {
        /// By the index given to each `xdg-output` object.
        outputs: HashMap<usize, Output>,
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

    delegate_noop!(State: ignore wl_output::WlOutput);
    delegate_noop!(State: ignore ZxdgOutputManagerV1);
    delegate_noop!(State: ignore OrgKdeKwinFakeInput);

    impl Dispatch<ZxdgOutputV1, usize> for State {
        fn event(
            state: &mut Self,
            _: &ZxdgOutputV1,
            event: zxdg_output_v1::Event,
            index: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let output = state.outputs.entry(*index).or_default();
            match event {
                zxdg_output_v1::Event::LogicalPosition { x, y } => output.position = (x, y),
                zxdg_output_v1::Event::LogicalSize { width, height } => {
                    output.size = (width, height);
                }
                zxdg_output_v1::Event::Name { name } => output.name = name,
                zxdg_output_v1::Event::Description { description } => {
                    output.description = description;
                }
                _ => {}
            }
        }
    }

    pub(super) fn available() -> bool {
        let Ok(connection) = Connection::connect_to_env() else {
            return false;
        };
        let Ok((globals, _queue)) = registry_queue_init::<State>(&connection) else {
            return false;
        };
        globals.contents().with_list(|list| {
            list.iter()
                .any(|g| g.interface == INTERFACE && g.version >= MIN_VERSION)
        })
    }

    /// Connects, then replays on a thread of its own what the returned
    /// sender queues, until it is dropped.
    pub(super) fn start(area: ScreenArea) -> Result<Sender<Queued>, String> {
        let connection =
            Connection::connect_to_env().map_err(|e| format!("no Wayland session: {e}"))?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection)
            .map_err(|e| format!("Wayland registry: {e}"))?;
        let handle = queue.handle();
        let fake: OrgKdeKwinFakeInput = globals
            .bind(&handle, MIN_VERSION..=MAX_VERSION, ())
            .map_err(|_| "the compositor cannot replay input (KDE Plasma only)")?;
        let manager: ZxdgOutputManagerV1 = globals
            .bind(&handle, 1..=3, ())
            .map_err(|_| "the compositor does not describe its outputs")?;
        let outputs: Vec<wl_output::WlOutput> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| {
                    globals
                        .registry()
                        .bind(g.name, g.version.min(4), &handle, ())
                })
                .collect()
        });
        let xdg: Vec<ZxdgOutputV1> = outputs
            .iter()
            .enumerate()
            .map(|(i, o)| manager.get_xdg_output(o, &handle, i))
            .collect();
        fake.authenticate(
            "Kastio".into(),
            "to let the device you cast to use the pointer".into(),
        );
        let mut state = State::default();
        queue
            .roundtrip(&mut state)
            .map_err(|e| format!("Wayland: {e}"))?;
        let (events, received) = channel();
        std::thread::Builder::new()
            .name("kastio-input".into())
            .spawn(move || {
                // Kept alive with the thread, so the outputs stay described.
                let _keep = (outputs, xdg, manager);
                run(&connection, &mut queue, &mut state, &fake, &area, &received);
                fake.destroy();
                let _ = connection.flush();
            })
            .map_err(|e| e.to_string())?;
        Ok(events)
    }

    fn run(
        connection: &Connection,
        queue: &mut EventQueue<State>,
        state: &mut State,
        fake: &OrgKdeKwinFakeInput,
        area: &ScreenArea,
        received: &Receiver<Queued>,
    ) {
        let mut warned = false;
        while let Ok((pointer, picture)) = received.recv() {
            // Picks up moved or rescaled outputs before placing the pointer.
            if let Some(guard) = connection.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(state);
            let Some(rect) = rect_of(area, state) else {
                if !warned {
                    log::warn!("cast: cannot find the shared screen to replay input on");
                    warned = true;
                }
                continue;
            };
            let s = step(&pointer, rect, picture);
            fake.pointer_motion_absolute(s.at.0, s.at.1);
            match s.action {
                Action::Move => {}
                Action::Button(code, down) => fake.button(code, u32::from(down)),
                Action::Scroll(dx, dy) => {
                    // wl_pointer axes: 0 vertical, 1 horizontal.
                    if dy != 0.0 {
                        fake.axis(0, dy);
                    }
                    if dx != 0.0 {
                        fake.axis(1, dx);
                    }
                }
            }
            if let Err(e) = connection.flush() {
                log::warn!("cast: input stopped: {e}");
                return;
            }
        }
    }

    /// Where the output named after `name` is now, on a connection of its own.
    #[cfg(test)]
    pub(super) fn find_output(name: &str) -> Option<Rect> {
        let connection = Connection::connect_to_env().ok()?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
        let handle = queue.handle();
        let manager: ZxdgOutputManagerV1 = globals.bind(&handle, 1..=3, ()).ok()?;
        let outputs: Vec<wl_output::WlOutput> = globals.contents().with_list(|list| {
            list.iter()
                .filter(|g| g.interface == "wl_output")
                .map(|g| {
                    globals
                        .registry()
                        .bind(g.name, g.version.min(4), &handle, ())
                })
                .collect()
        });
        let _xdg: Vec<ZxdgOutputV1> = outputs
            .iter()
            .enumerate()
            .map(|(i, o)| manager.get_xdg_output(o, &handle, i))
            .collect();
        let mut state = State::default();
        queue.roundtrip(&mut state).ok()?;
        for o in state.outputs.values() {
            eprintln!("output {:?} ({:?})", o.name, o.description);
        }
        rect_of(&ScreenArea::Output(name.to_owned()), &state)
    }

    /// The area's rectangle now; a named display is found by the name KWin
    /// derived from the one Kastio gave it.
    fn rect_of(area: &ScreenArea, state: &State) -> Option<Rect> {
        match area {
            ScreenArea::Rect {
                x,
                y,
                width,
                height,
            } => Some(Rect {
                x: f64::from(*x),
                y: f64::from(*y),
                width: f64::from(*width),
                height: f64::from(*height),
            }),
            ScreenArea::Output(name) => state
                .outputs
                .values()
                .find(|o| o.name.contains(name.as_str()) || o.description.contains(name.as_str()))
                .filter(|o| o.size.0 > 0 && o.size.1 > 0)
                .map(|o| Rect {
                    x: f64::from(o.position.0),
                    y: f64::from(o.position.1),
                    width: f64::from(o.size.0),
                    height: f64::from(o.size.1),
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 1920.0,
        y: 0.0,
        width: 960.0,
        height: 720.0,
    };

    fn at(kind: PointerKind, x: u16, y: u16) -> Pointer {
        Pointer { kind, x, y }
    }

    #[test]
    fn positions_land_inside_the_area_from_edge_to_edge() {
        let first = step(&at(PointerKind::Move, 0, 0), AREA, (1440, 1080));
        let last = step(
            &at(PointerKind::Move, u16::MAX, u16::MAX),
            AREA,
            (1440, 1080),
        );
        assert!(first.at.0 >= 1920.0 && first.at.0 < 1921.0, "{first:?}");
        assert!(last.at.0 < 2880.0 && last.at.0 > 2879.0, "{last:?}");
        assert!(last.at.1 < 720.0 && last.at.1 > 719.0, "{last:?}");
    }

    #[test]
    fn buttons_map_to_linux_codes() {
        let press = step(
            &at(PointerKind::Press(Button::Secondary), 0, 0),
            AREA,
            (1440, 1080),
        );
        assert_eq!(press.action, Action::Button(BTN_RIGHT, true));
        let release = step(
            &at(PointerKind::Release(Button::Primary), 0, 0),
            AREA,
            (1440, 1080),
        );
        assert_eq!(release.action, Action::Button(BTN_LEFT, false));
    }

    #[test]
    fn scroll_is_scaled_from_picture_pixels_to_logical_ones() {
        // The picture is 1440 wide on a display 960 logical pixels wide.
        let scroll = step(
            &at(PointerKind::Scroll { dx: 144, dy: -108 }, 0, 0),
            AREA,
            (1440, 1080),
        );
        assert_eq!(scroll.action, Action::Scroll(96.0, -72.0));
    }
}

/// Needs KDE Plasma on Wayland, and moves the real pointer: run with
/// `cargo test -p kastio-desktop -- --ignored replays_a_move_on_kwin`.
#[cfg(all(test, target_os = "linux"))]
mod on_kwin {
    use super::*;

    #[test]
    #[ignore = "moves the pointer of the running KDE session"]
    fn replays_a_move_on_kwin() {
        assert!(available(), "KWin offers fake input");
        let area = ScreenArea::Rect {
            x: 0,
            y: 0,
            width: 1000,
            height: 1000,
        };
        let replayer = Replayer::start(area).expect("starts");
        // 0.3 of the way across and down: logical (300, 300).
        let third = (f64::from(u16::MAX) * 0.3) as u16;
        let to = Pointer {
            kind: PointerKind::Move,
            x: third,
            y: third,
        };
        replayer.replay(to, (1000, 1000));
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

/// Adds a display for a moment, as a cast to an iPad does: run with
/// `cargo test -p kastio-desktop -- --ignored --nocapture an_added_display_is_found`.
#[cfg(all(test, target_os = "linux"))]
mod added_display {
    use super::kwin;
    use crate::send::capture::VirtualOutputForTest;

    #[test]
    #[ignore = "adds a display to the running KDE session for a moment"]
    fn an_added_display_is_found_by_its_name() {
        let name = "Kastio probe (Kastio)";
        let _output = VirtualOutputForTest::create(name, 1440, 1080).expect("KWin adds it");
        let rect = kwin::find_output(name).expect("found by name");
        eprintln!("added display at {rect:?}");
        assert!(rect.width > 0.0 && rect.height > 0.0);
    }
}
