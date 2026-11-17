// SPDX-License-Identifier: GPL-3.0-or-later

//! Kastio for the desktop. `kastio` waits on the local network until a phone
//! casts to it, then shows the cast in a window.
//!
//! ```text
//! kastio [--name NAME]
//! ```
//!
//! Keys: F11 or F toggles full screen, Esc leaves full screen or ends the
//! cast. Closing the window ends the cast and quits.

mod receiver;
mod render;
mod video;

use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::receiver::{Command, PictureSlot, Status};
use crate::render::Renderer;

struct App {
    commands: UnboundedSender<Command>,
    picture: PictureSlot,
    window: Option<Arc<Window>>,
    renderer: Option<Renderer>,
}

impl App {
    fn set_title(&self, title: &str) {
        if let Some(w) = &self.window {
            w.set_title(title);
        }
    }

    fn redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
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
            .with_title("Kastio")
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
                let _ = self.commands.send(Command::Quit);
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

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, status: Status) {
        match status {
            Status::Waiting(name) => {
                self.set_title(&format!("Kastio · waiting for a phone · {name}"));
                if let Some(r) = &mut self.renderer {
                    r.clear_picture();
                }
                self.redraw();
            }
            Status::Casting => self.set_title("Kastio · casting"),
            Status::NewPicture => {
                let frame = self
                    .picture
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                if let (Some(frame), Some(r)) = (frame, &mut self.renderer) {
                    r.set_picture(&frame);
                    self.redraw();
                }
            }
        }
    }
}

fn host_name() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "desktop".into())
}

fn main() -> ExitCode {
    let mut name = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--name" => name = args.next(),
            "receive" => {}
            other => {
                eprintln!("kastio: unknown argument {other}\nusage: kastio [--name NAME]");
                return ExitCode::FAILURE;
            }
        }
    }
    let host = host_name();
    let name = name.unwrap_or_else(|| host.clone());

    let event_loop = match EventLoop::<Status>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("kastio: no event loop: {e}");
            return ExitCode::FAILURE;
        }
    };
    let proxy = event_loop.create_proxy();
    let (commands, command_rx) = unbounded_channel();
    let picture: PictureSlot = Arc::new(Mutex::new(None));
    let receiver_picture = Arc::clone(&picture);
    let receiver = thread::spawn(move || {
        let notify: receiver::Notify = Box::new(move |status| proxy.send_event(status).is_ok());
        receiver::run(
            &name,
            &format!("desktop:{host}"),
            &receiver_picture,
            &notify,
            command_rx,
        );
    });
    let mut app = App {
        commands,
        picture,
        window: None,
        renderer: None,
    };
    let result = event_loop.run_app(&mut app);
    let _ = app.commands.send(Command::Quit);
    let _ = receiver.join();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kastio: {e}");
            ExitCode::FAILURE
        }
    }
}
