// SPDX-License-Identifier: GPL-3.0-or-later

//! The player: `kastio play`, started by the app for one cast. It reads the
//! launch parameters as the first line on stdin (not argv, where other users
//! could read the pairing token), shows the cast in its window, reports on
//! stdout (see [`crate::ipc`]) and exits when the cast ends. `end` on stdin,
//! or the app going away, ends the cast.
//!
//! Keys: F11 or F toggles full screen, I shows or hides the status badge,
//! Esc leaves full screen or ends the cast. Closing the window ends the cast.

use std::io::BufRead;
use std::process::ExitCode;
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{ElementState, KeyEvent, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::ipc::{self, HealthReport, PlayerEvent};
use crate::overlay;
use crate::receiver::{self, Command, Shared, Status};
use crate::render::Renderer;
use crate::sync;

struct App {
    commands: UnboundedSender<Command>,
    shared: Shared,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
    /// The status badge is shown while casting unless hidden with I.
    badge: bool,
    /// The window has taken the picture's shape.
    shaped: bool,
}

impl App {
    fn redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    /// Gives the window the picture's shape once, at the start of the cast,
    /// so there are no bars until the user resizes it.
    fn take_shape(&mut self, width: u32, height: u32) {
        let Some(window) = &self.window else {
            return;
        };
        if window.fullscreen().is_some() {
            return;
        }
        let current = window.inner_size();
        let screen = window
            .current_monitor()
            .map(|m| m.size())
            .unwrap_or(current);
        let (w, h) = shape_to(current.width, width, height, screen.height * 9 / 10);
        // `Some` means the size was applied at once (Wayland does this), and
        // no Resized event follows: tell the renderer here, or it keeps
        // drawing at the old size and the compositor stretches the picture.
        if let (Some(applied), Some(r)) = (
            window.request_inner_size(PhysicalSize::new(w, h)),
            &mut self.renderer,
        ) {
            r.resize(applied.width, applied.height);
        }
    }

    /// Redraws the badge from the latest measurement, or hides it.
    fn update_badge(&mut self) {
        let health = *self
            .shared
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let image = health.filter(|_| self.badge).map(|h| overlay::draw(&h));
        if let Some(r) = &mut self.renderer {
            r.set_badge(image.as_ref());
        }
        self.redraw();
    }

    fn key(&mut self, key: &Key) {
        let Some(window) = &self.window else {
            return;
        };
        let fullscreen = window.fullscreen().is_some();
        match key {
            Key::Named(NamedKey::F11) => {
                window.set_fullscreen((!fullscreen).then_some(Fullscreen::Borderless(None)))
            }
            Key::Character(c) if c.eq_ignore_ascii_case("f") => {
                window.set_fullscreen((!fullscreen).then_some(Fullscreen::Borderless(None)));
            }
            Key::Character(c) if c.eq_ignore_ascii_case("i") => {
                self.badge = !self.badge;
                self.update_badge();
            }
            Key::Named(NamedKey::Escape) if fullscreen => window.set_fullscreen(None),
            Key::Named(NamedKey::Escape) => {
                let _ = self.commands.send(Command::EndCast);
            }
            _ => {}
        }
    }
}

impl ApplicationHandler<Status> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("Kastio · casting")
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        let window = match event_loop.create_window(attributes) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("kastio: no window: {e}");
                event_loop.exit();
                return;
            }
        };
        match pollster::block_on(Renderer::new(Arc::clone(&window))) {
            Ok(r) => self.renderer = Some(r),
            Err(e) => {
                eprintln!("kastio: no GPU renderer: {e}");
                event_loop.exit();
                return;
            }
        }
        self.window = Some(window);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                let _ = self.commands.send(Command::EndCast);
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(size.width, size.height);
                }
                self.redraw();
            }
            WindowEvent::RedrawRequested => {
                if let Some(r) = &mut self.renderer {
                    r.draw();
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        state: ElementState::Pressed,
                        logical_key,
                        ..
                    },
                ..
            } => self.key(&logical_key),
            _ => {}
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, status: Status) {
        match status {
            Status::Casting => {}
            Status::Ended(_) => event_loop.exit(),
            Status::NewPicture => self.present_due(event_loop),
            Status::Health => self.update_badge(),
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if let StartCause::ResumeTimeReached { .. } = cause {
            self.present_due(event_loop);
        }
    }
}

impl App {
    /// Shows the newest picture whose time has come on the audio clock, and
    /// wakes again when the next one is due. Without sound, pictures show as
    /// they arrive.
    fn present_due(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let clock = sync::read(&self.shared.clock).map(|c| c.pts_at(now));
        let (frame, wait) = {
            let mut queue = self
                .shared
                .pictures
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match clock {
                None => (queue.drain(..).next_back(), None),
                Some(now_us) => {
                    let pts: Vec<u64> = queue.iter().map(|f| f.pts_us).collect();
                    let choice = sync::choose(&pts, now_us);
                    let frame = choice.show.and_then(|i| queue.drain(..=i).next_back());
                    (frame, choice.wait_us)
                }
            }
        };
        if let (Some(frame), Some(r)) = (frame, &mut self.renderer) {
            r.set_picture(&frame);
            if !self.shaped {
                self.shaped = true;
                self.take_shape(frame.width, frame.height);
            }
            self.redraw();
        }
        event_loop.set_control_flow(match wait {
            Some(us) => ControlFlow::WaitUntil(now + Duration::from_micros(us)),
            None => ControlFlow::Wait,
        });
    }
}

/// One line to the app.
fn tell_app(event: &PlayerEvent) {
    println!("{}", ipc::encode(event));
}

/// Runs the player until the cast ends.
pub fn run() -> ExitCode {
    let mut stdin = std::io::stdin().lock();
    let mut launch = String::new();
    if stdin.read_line(&mut launch).unwrap_or(0) == 0 {
        eprintln!("kastio play: expected the launch parameters on stdin");
        return ExitCode::FAILURE;
    }
    drop(stdin);

    let event_loop = match EventLoop::<Status>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("kastio play: no event loop: {e}");
            return ExitCode::FAILURE;
        }
    };
    let proxy = event_loop.create_proxy();
    let (commands, command_rx) = unbounded_channel();

    // `end` from the app, or the app going away (stdin closes), ends the cast.
    let from_app = commands.clone();
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(l) if l.trim() == ipc::END => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let _ = from_app.send(Command::EndCast);
    });

    let shared = Shared::default();
    let receiver_shared = shared.clone();
    let receiver = thread::spawn(move || {
        let health = Arc::clone(&receiver_shared.health);
        let notify: receiver::Notify = Box::new(move |status| {
            match &status {
                Status::Casting => tell_app(&PlayerEvent::Casting),
                Status::Health => {
                    if let Some(h) = *health.lock().unwrap_or_else(PoisonError::into_inner) {
                        tell_app(&PlayerEvent::Health(HealthReport::from(&h)));
                    }
                }
                Status::Ended(reason) => tell_app(&PlayerEvent::Ended {
                    reason: reason.clone(),
                }),
                Status::NewPicture => {}
            }
            proxy.send_event(status).is_ok()
        });
        receiver::play(launch.trim(), &receiver_shared, &notify, command_rx);
    });
    let mut app = App {
        commands,
        shared,
        window: None,
        renderer: None,
        badge: true,
        shaped: false,
    };
    let result = event_loop.run_app(&mut app);
    // Ends the cast if the window went first; the receiver then says bye.
    let _ = app.commands.send(Command::EndCast);
    let _ = receiver.join();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kastio play: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A window size with the picture's shape: the current width and a matching
/// height, narrowed if that height would exceed `max_height`.
fn shape_to(
    window_width: u32,
    picture_width: u32,
    picture_height: u32,
    max_height: u32,
) -> (u32, u32) {
    let (pw, ph) = (
        u64::from(picture_width.max(1)),
        u64::from(picture_height.max(1)),
    );
    let mut w = u64::from(window_width.max(1));
    let mut h = w * ph / pw;
    if h > u64::from(max_height) {
        h = u64::from(max_height.max(1));
        w = h * pw / ph;
    }
    (
        u32::try_from(w).unwrap_or(u32::MAX),
        u32::try_from(h).unwrap_or(u32::MAX),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_to_should_keep_width_for_wide_picture() {
        assert_eq!(shape_to(1920, 1920, 848, 1300), (1920, 848));
    }

    #[test]
    fn shape_to_should_narrow_tall_picture_to_fit_screen() {
        assert_eq!(shape_to(1280, 480, 1072, 972), (435, 972));
    }
}
