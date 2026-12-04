// SPDX-License-Identifier: GPL-3.0-or-later

//! The tray icon while the app runs in the background: a status line, a
//! "Cast screen to" submenu with the TVs found on the network, End cast and
//! Quit. On Linux it is a StatusNotifierItem over D-Bus (KDE shows these
//! natively; GNOME needs the AppIndicator extension).

use std::cell::RefCell;
#[cfg(not(target_os = "macos"))]
use std::process::ExitCode;

use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};

use crate::send::quality::{FRAME_RATES, Resolution};
use crate::send::{Screen, Sound};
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

/// What the user picked in the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Cast this screen to the device with this id.
    CastTo(String),
    /// Mirror a screen or extend to a new display from the next cast on.
    SetScreen(Screen),
    /// Use this resolution from the next cast on.
    SetResolution(Resolution),
    /// Use this frame rate from the next cast on.
    SetFps(u32),
    /// Take the cast's sound this way from the next cast on.
    SetSound(Sound),
    /// Whether apps already playing move to the cast's output, from the next cast on.
    SetMovePlaying(bool),
    /// Whether to look for a newer release once a day.
    SetCheckUpdates(bool),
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
    /// Empty where the desktop cannot add a display.
    screens: Vec<(CheckMenuItem, Screen)>,
    resolutions: Vec<(CheckMenuItem, Resolution)>,
    frame_rates: Vec<(CheckMenuItem, u32)>,
    sounds: Vec<(CheckMenuItem, Sound)>,
    move_playing: CheckMenuItem,
    end: MenuItem,
    /// The app's version, or the newer one to update to; made at the start
    /// and retitled, since adding entries to an open menu closes it on macOS.
    version: MenuItem,
    /// The release page "Update to …" opens, once a newer release is found.
    update_page: RefCell<Option<String>>,
    check_updates: CheckMenuItem,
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
    pub fn new(
        status: &str,
        Choices {
            screen,
            can_extend,
            resolution,
            fps,
            sound,
            move_playing,
            check_updates,
        }: Choices,
    ) -> Result<Self, String> {
        let status_item = MenuItem::new(status, false, None);
        let cast_to = Submenu::new("Cast screen to", true);
        let searching = MenuItem::new(SEARCHING, false, None);
        cast_to.append(&searching).map_err(|e| e.to_string())?;
        // Only offered where the desktop can add a display.
        let screen_menu = Submenu::new("Screen", true);
        let screens: Vec<_> = if can_extend {
            Screen::ALL
                .into_iter()
                .map(|s| (CheckMenuItem::new(s.label(), true, s == screen, None), s))
                .collect()
        } else {
            Vec::new()
        };
        for (item, _) in &screens {
            screen_menu.append(item).map_err(|e| e.to_string())?;
        }
        let resolution_menu = Submenu::new("Resolution", true);
        let resolutions: Vec<_> = Resolution::ALL
            .into_iter()
            .map(|r| {
                (
                    CheckMenuItem::new(r.label(), true, r == resolution, None),
                    r,
                )
            })
            .collect();
        for (item, _) in &resolutions {
            resolution_menu.append(item).map_err(|e| e.to_string())?;
        }
        let fps_menu = Submenu::new("Frame rate", true);
        let frame_rates: Vec<_> = FRAME_RATES
            .into_iter()
            .map(|f| {
                (
                    CheckMenuItem::new(format!("{f} fps"), true, f == fps, None),
                    f,
                )
            })
            .collect();
        for (item, _) in &frame_rates {
            fps_menu.append(item).map_err(|e| e.to_string())?;
        }
        let sound_menu = Submenu::new("Sound", true);
        let sounds: Vec<_> = Sound::ALL
            .into_iter()
            .map(|s| (CheckMenuItem::new(s.label(), true, s == sound, None), s))
            .collect();
        for (item, _) in &sounds {
            sound_menu.append(item).map_err(|e| e.to_string())?;
        }
        let move_playing =
            CheckMenuItem::new("Move playing apps to the TV", true, move_playing, None);
        sound_menu
            .append_items(&[&PredefinedMenuItem::separator(), &move_playing])
            .map_err(|e| e.to_string())?;
        let end = MenuItem::new("End cast", false, None);
        let version = MenuItem::new(version_text(), false, None);
        let check_updates = CheckMenuItem::new("Check for updates", true, check_updates, None);
        let quit = MenuItem::new("Quit Kastio", true, None);
        let menu = Menu::new();
        let separator = PredefinedMenuItem::separator();
        let mut items: Vec<&dyn tray_icon::menu::IsMenuItem> =
            vec![&status_item, &separator, &cast_to];
        if !screens.is_empty() {
            items.push(&screen_menu);
        }
        let separator_2 = PredefinedMenuItem::separator();
        items.extend([
            &resolution_menu as &dyn tray_icon::menu::IsMenuItem,
            &fps_menu,
            &sound_menu,
            &end,
            &separator_2,
            &version,
            &check_updates,
            &quit,
        ]);
        for item in items {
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
            screens,
            resolutions,
            frame_rates,
            sounds,
            move_playing,
            entries: RefCell::new(vec![searching]),
            devices: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
            end,
            version,
            update_page: RefCell::new(None),
            check_updates,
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
            if let Some(screen) = pick(&self.screens, &event.id) {
                return Some(Action::SetScreen(screen));
            }
            if let Some(resolution) = pick(&self.resolutions, &event.id) {
                return Some(Action::SetResolution(resolution));
            }
            if let Some(fps) = pick(&self.frame_rates, &event.id) {
                return Some(Action::SetFps(fps));
            }
            if let Some(sound) = pick(&self.sounds, &event.id) {
                return Some(Action::SetSound(sound));
            }
            if event.id == *self.move_playing.id() {
                // The toolkit has already toggled the check mark.
                return Some(Action::SetMovePlaying(self.move_playing.is_checked()));
            }
            if event.id == *self.check_updates.id() {
                return Some(Action::SetCheckUpdates(self.check_updates.is_checked()));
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

/// The saved choices the menu starts with.
#[derive(Debug, Clone, Copy)]
pub struct Choices {
    pub screen: Screen,
    /// Whether the desktop can add a display, so extending is offered.
    pub can_extend: bool,
    pub resolution: Resolution,
    pub fps: u32,
    pub sound: Sound,
    /// Whether apps already playing move to the cast's output.
    pub move_playing: bool,
    pub check_updates: bool,
}

/// Elsewhere the tray lives on the app's own thread: KSNI serves D-Bus from
/// a thread of its own.
#[cfg(not(target_os = "macos"))]
pub type Tray = TrayMenu;

/// Shows the tray with `status` and runs `run` with it (or without one, on
/// a desktop that has no tray) until it returns.
#[cfg(not(target_os = "macos"))]
pub fn with_tray(
    status: &str,
    choices: Choices,
    run: impl FnOnce(Option<&Tray>) -> ExitCode,
) -> ExitCode {
    let tray = TrayMenu::new(status, choices)
        .map_err(|e| eprintln!("kastio: no tray icon: {e}"))
        .ok();
    let code = run(tray.as_ref());
    // Dropping the tray stops KSNI's D-Bus thread, and zbus (in tokio mode)
    // spawns a task there with no runtime, which panics. The process exits
    // next, and the panel drops the icon when the D-Bus connection closes.
    std::mem::forget(tray);
    code
}

#[cfg(target_os = "macos")]
pub use macos::{Tray, with_tray};

/// macOS: the menu bar needs the main thread's event loop, and an open menu
/// holds that thread until it closes. So the main thread runs only the
/// event loop and the menu, and the app runs on a thread of its own with a
/// [`Tray`] that passes updates in and choices out.
#[cfg(target_os = "macos")]
mod macos {
    use std::process::ExitCode;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};

    use winit::application::ApplicationHandler;
    use winit::event::{StartCause, WindowEvent};
    use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    use winit::window::WindowId;

    use super::{Action, Choices, Target, TrayMenu};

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
        choices: Choices,
        menu: Option<TrayMenu>,
        actions: Sender<Action>,
    }

    impl ApplicationHandler<Update> for MenuBar {
        fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
            // The icon may only be made once the loop runs (tray-icon docs).
            if cause == StartCause::Init {
                self.menu = TrayMenu::new(&self.status, self.choices)
                    .map_err(|e| eprintln!("kastio: no menu-bar icon: {e}"))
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

    /// Runs the menu bar on this (the main) thread, as a menu-bar app with
    /// no Dock icon, and `run` on another until it returns.
    pub fn with_tray(
        status: &str,
        choices: Choices,
        run: impl FnOnce(Option<&Tray>) -> ExitCode + Send + 'static,
    ) -> ExitCode {
        let event_loop = match EventLoop::<Update>::with_user_event()
            .with_activation_policy(ActivationPolicy::Accessory)
            .build()
        {
            Ok(event_loop) => event_loop,
            Err(e) => {
                eprintln!("kastio: no menu-bar icon: {e}");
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
                eprintln!("kastio: cannot start: {e}");
                return ExitCode::FAILURE;
            }
        };
        let mut bar = MenuBar {
            status: status.to_owned(),
            choices,
            menu: None,
            actions: actions_tx,
        };
        if let Err(e) = event_loop.run_app(&mut bar) {
            eprintln!("kastio: menu bar stopped: {e}");
        }
        worker.join().unwrap_or(ExitCode::FAILURE)
    }
}

/// Checks the clicked entry of a one-of-many submenu and unchecks the rest
/// (the toolkit toggles a check item on its own); returns its value.
fn pick<T: Copy>(entries: &[(CheckMenuItem, T)], clicked: &MenuId) -> Option<T> {
    let value = entries.iter().find(|(item, _)| item.id() == clicked)?.1;
    for (item, _) in entries {
        item.set_checked(item.id() == clicked);
    }
    Some(value)
}
