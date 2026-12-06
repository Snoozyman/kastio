// SPDX-License-Identifier: GPL-3.0-or-later

//! The tray icon while the app runs in the background: a status line, a
//! "Cast screen to" submenu with the TVs found on the network, End cast,
//! Settings… and Quit. The cast choices live in the settings window, as a
//! tray menu closes on every click. On Linux it is a StatusNotifierItem over
//! D-Bus (KDE shows these natively; GNOME needs the AppIndicator extension).

use std::cell::RefCell;
#[cfg(not(any(target_os = "macos", windows)))]
use std::process::ExitCode;

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// Rendered by `apps/assets/render.sh` from `icon.svg`.
#[cfg(not(target_os = "macos"))]
const ICON_RGBA: &[u8] = include_bytes!("../assets/tray-64.rgba");
#[cfg(not(target_os = "macos"))]
const ICON_SIZE: u32 = 64;
/// The macOS menu bar wants a template: the glyph alone, which macOS tints.
/// Rendered by `apps/assets/render.sh` from `tray-template.svg`.
#[cfg(target_os = "macos")]
const ICON_RGBA: &[u8] = include_bytes!("../assets/tray-template-44.rgba");
#[cfg(target_os = "macos")]
const ICON_SIZE: u32 = 44;

/// The icon for a window's title bar and taskbar button on Windows: the
/// tray's image. Elsewhere the desktop finds it from the app's own files.
#[cfg(windows)]
#[must_use]
pub fn window_icon() -> Option<winit::window::Icon> {
    winit::window::Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE)
        .map_err(|e| log::warn!("kastio: no window icon: {e}"))
        .ok()
}

/// What the user picked in the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Cast this screen to the device with this id.
    CastTo(String),
    /// Open the settings window.
    OpenSettings,
    /// Open this web page (the newer release).
    OpenPage(String),
    EndCast,
    Quit,
}

/// A device to offer in the "Cast screen to" submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The device id `kastio cast --tv` takes.
    pub id: String,
    /// What the menu shows.
    pub label: String,
}

/// The tray icon and its menu; lives on the thread that made it.
pub struct TrayMenu {
    icon: TrayIcon,
    status: MenuItem,
    cast_to: Submenu,
    /// The submenu's entries in order; the first is the placeholder while no TV is found.
    entries: RefCell<Vec<MenuItem>>,
    /// The device each entry casts to, by position.
    devices: RefCell<Vec<String>>,
    shown: RefCell<Vec<Target>>,
    end: MenuItem,
    /// The app's version, or the newer one to update to; made at the start
    /// and retitled, since adding entries to an open menu closes it on macOS.
    version: MenuItem,
    /// The release page "Update to …" opens, once a newer release is found.
    update_page: RefCell<Option<String>>,
    settings: MenuItem,
    quit: MenuItem,
}

const SEARCHING: &str = "Searching for TVs…";

fn version_text() -> String {
    format!("Kastio {}", env!("CARGO_PKG_VERSION"))
}

impl TrayMenu {
    /// Shows the icon with `status` as its first menu line.
    ///
    /// # Errors
    ///
    /// Returns a message if the desktop has no tray.
    pub fn new(status: &str) -> Result<Self, String> {
        let status_item = MenuItem::new(status, false, None);
        let cast_to = Submenu::new("Cast screen to", true);
        let searching = MenuItem::new(SEARCHING, false, None);
        cast_to.append(&searching).map_err(|e| e.to_string())?;
        let end = MenuItem::new("End cast", false, None);
        let version = MenuItem::new(version_text(), false, None);
        // The choices live in a window: a tray menu closes on every click.
        let settings = MenuItem::new("Settings…", true, None);
        let quit = MenuItem::new("Quit Kastio", true, None);
        let menu = Menu::new();
        for item in [
            &status_item as &dyn tray_icon::menu::IsMenuItem,
            &PredefinedMenuItem::separator(),
            &cast_to,
            &end,
            &settings,
            &PredefinedMenuItem::separator(),
            &version,
            &quit,
        ] {
            menu.append(item).map_err(|e| e.to_string())?;
        }
        let icon =
            Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE).map_err(|e| e.to_string())?;
        let builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(status);
        // On macOS the icon is a template, and a title would be text beside
        // it in the menu bar.
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(not(target_os = "macos"))]
        let builder = builder.with_icon(icon).with_title("Kastio");
        let tray = builder.build().map_err(|e| e.to_string())?;
        Ok(Self {
            icon: tray,
            status: status_item,
            cast_to,
            entries: RefCell::new(vec![searching]),
            devices: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
            end,
            version,
            update_page: RefCell::new(None),
            settings,
            quit,
        })
    }

    /// Offers the update to `newer`, opening `page`; `None` takes the offer back.
    pub fn set_update(&self, update: Option<(String, String)>) {
        match &update {
            Some((newer, _)) => self.version.set_text(format!("Update to Kastio {newer}…")),
            None => self.version.set_text(version_text()),
        }
        self.version.set_enabled(update.is_some());
        *self.update_page.borrow_mut() = update.map(|(_, page)| page);
    }

    pub fn set_status(&self, text: &str) {
        self.status.set_text(text);
        let _ = self.icon.set_tooltip(Some(text));
    }

    /// End cast is only offered while a cast runs, and casting the screen only while none does.
    pub fn set_casting(&self, casting: bool) {
        self.end.set_enabled(casting);
        self.cast_to.set_enabled(!casting);
    }

    /// Updates the "Cast screen to" entries in place; unchanged lists leave the menu alone.
    ///
    /// Entries are retitled rather than rebuilt, and the submenu is never emptied:
    /// on macOS rebuilding it closes the menu while it is open.
    pub fn set_targets(&self, targets: &[Target]) {
        if *self.shown.borrow() == targets {
            return;
        }
        let mut entries = self.entries.borrow_mut();
        let wanted = targets.len().max(1);
        while entries.len() < wanted {
            let item = MenuItem::new("", false, None);
            if self.cast_to.append(&item).is_err() {
                break;
            }
            entries.push(item);
        }
        while entries.len() > wanted && self.cast_to.remove_at(entries.len() - 1).is_some() {
            entries.pop();
        }
        for (index, item) in entries.iter().enumerate() {
            if let Some(target) = targets.get(index) {
                item.set_text(&target.label);
                item.set_enabled(true);
            } else {
                item.set_text(if index == 0 { "No TVs found" } else { "" });
                item.set_enabled(false);
            }
        }
        *self.devices.borrow_mut() = targets.iter().map(|t| t.id.clone()).collect();
        *self.shown.borrow_mut() = targets.to_vec();
    }

    fn target_for(&self, id: &MenuId) -> Option<String> {
        let index = self
            .entries
            .borrow()
            .iter()
            .position(|item| item.id() == id)?;
        self.devices.borrow().get(index).cloned()
    }

    /// The next menu choice, if any.
    #[must_use]
    pub fn poll(&self) -> Option<Action> {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *self.end.id() {
                return Some(Action::EndCast);
            }
            if event.id == *self.quit.id() {
                return Some(Action::Quit);
            }
            if let Some(device) = self.target_for(&event.id) {
                return Some(Action::CastTo(device));
            }
            if event.id == *self.settings.id() {
                return Some(Action::OpenSettings);
            }
            if event.id == *self.version.id() {
                if let Some(page) = self.update_page.borrow().clone() {
                    return Some(Action::OpenPage(page));
                }
            }
        }
        None
    }
}

/// On Linux the tray lives on the app's own thread: KSNI serves D-Bus from
/// a thread of its own.
#[cfg(not(any(target_os = "macos", windows)))]
pub type Tray = TrayMenu;

/// Shows the tray with `status` and runs `run` with it (or without one, on
/// a desktop that has no tray) until it returns.
#[cfg(not(any(target_os = "macos", windows)))]
pub fn with_tray(status: &str, run: impl FnOnce(Option<&Tray>) -> ExitCode) -> ExitCode {
    let tray = TrayMenu::new(status)
        .map_err(|e| log::warn!("kastio: no tray icon: {e}"))
        .ok();
    let code = run(tray.as_ref());
    // Dropping the tray stops KSNI's D-Bus thread, and zbus (in tokio mode)
    // spawns a task there with no runtime, which panics. The process exits
    // next, and the panel drops the icon when the D-Bus connection closes.
    std::mem::forget(tray);
    code
}

#[cfg(any(target_os = "macos", windows))]
pub use event_loop::{Tray, with_tray};

/// macOS and Windows: the icon needs an event loop on the thread that made
/// it (on macOS the main thread), and an open menu holds that thread until
/// it closes. So the main thread runs only the event loop and the menu, and
/// the app runs on a thread of its own with a [`Tray`] that passes updates
/// in and choices out.
#[cfg(any(target_os = "macos", windows))]
mod event_loop {
    use std::process::ExitCode;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};

    use winit::application::ApplicationHandler;
    use winit::event::{StartCause, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
    #[cfg(target_os = "macos")]
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    use winit::window::WindowId;

    use super::{Action, Target, TrayMenu};

    /// How often the menu's clicks are passed on.
    const MENU_POLL: Duration = Duration::from_millis(50);

    /// A change for the menu, from the app's thread.
    #[derive(Debug)]
    pub enum Update {
        Status(String),
        Casting(bool),
        Targets(Vec<Target>),
        /// A newer version and its release page, or none.
        Offer(Option<(String, String)>),
        /// The app has finished; the event loop ends.
        Exit,
    }

    /// The app's side of the tray: the same calls as the menu itself.
    pub struct Tray {
        proxy: EventLoopProxy<Update>,
        actions: Receiver<Action>,
    }

    impl Tray {
        pub fn set_status(&self, text: &str) {
            let _ = self.proxy.send_event(Update::Status(text.to_owned()));
        }

        pub fn set_casting(&self, casting: bool) {
            let _ = self.proxy.send_event(Update::Casting(casting));
        }

        pub fn set_targets(&self, targets: &[Target]) {
            let _ = self.proxy.send_event(Update::Targets(targets.to_vec()));
        }

        pub fn set_update(&self, update: Option<(String, String)>) {
            let _ = self.proxy.send_event(Update::Offer(update));
        }

        /// The next menu choice, if any.
        #[must_use]
        pub fn poll(&self) -> Option<Action> {
            self.actions.try_recv().ok()
        }
    }

    /// The main thread's side: the menu itself, made once the loop runs.
    struct MenuBar {
        status: String,
        menu: Option<TrayMenu>,
        actions: Sender<Action>,
    }

    impl ApplicationHandler<Update> for MenuBar {
        fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
            // The icon may only be made once the loop runs (tray-icon docs).
            if cause == StartCause::Init {
                self.menu = TrayMenu::new(&self.status)
                    .map_err(|e| log::warn!("kastio: no tray icon: {e}"))
                    .ok();
            }
            if let Some(menu) = &self.menu {
                while let Some(action) = menu.poll() {
                    let _ = self.actions.send(action);
                }
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + MENU_POLL));
        }

        fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

        fn user_event(&mut self, event_loop: &ActiveEventLoop, update: Update) {
            let Some(menu) = &self.menu else {
                if matches!(update, Update::Exit) {
                    event_loop.exit();
                }
                return;
            };
            match update {
                Update::Status(text) => menu.set_status(&text),
                Update::Casting(casting) => menu.set_casting(casting),
                Update::Targets(targets) => menu.set_targets(&targets),
                Update::Offer(update) => menu.set_update(update),
                Update::Exit => event_loop.exit(),
            }
        }
    }

    /// Runs the tray on this (the main) thread, on macOS as a menu-bar app
    /// with no Dock icon, and `run` on another until it returns.
    pub fn with_tray(
        status: &str,
        run: impl FnOnce(Option<&Tray>) -> ExitCode + Send + 'static,
    ) -> ExitCode {
        let mut builder = EventLoop::<Update>::with_user_event();
        #[cfg(target_os = "macos")]
        builder.with_activation_policy(ActivationPolicy::Accessory);
        let event_loop = match builder.build() {
            Ok(event_loop) => event_loop,
            Err(e) => {
                log::warn!("kastio: no tray icon: {e}");
                return run(None);
            }
        };
        let proxy = event_loop.create_proxy();
        let (actions_tx, actions) = channel();
        let tray = Tray {
            proxy: proxy.clone(),
            actions,
        };
        let worker = std::thread::Builder::new()
            .name("kastio-app".into())
            .spawn(move || {
                let code = run(Some(&tray));
                let _ = proxy.send_event(Update::Exit);
                code
            });
        let worker = match worker {
            Ok(worker) => worker,
            Err(e) => {
                log::error!("kastio: cannot start: {e}");
                return ExitCode::FAILURE;
            }
        };
        let mut bar = MenuBar {
            status: status.to_owned(),
            menu: None,
            actions: actions_tx,
        };
        if let Err(e) = event_loop.run_app(&mut bar) {
            log::warn!("kastio: tray stopped: {e}");
        }
        worker.join().unwrap_or(ExitCode::FAILURE)
    }
}
