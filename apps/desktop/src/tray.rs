// SPDX-License-Identifier: GPL-3.0-or-later

//! The tray icon while the app runs in the background: a status line, a
//! "Cast screen to" submenu with the TVs found on the network, End cast and
//! Quit. On Linux it is a StatusNotifierItem over D-Bus (KDE shows these
//! natively; GNOME needs the AppIndicator extension).

use std::cell::RefCell;

use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};

use crate::send::Sound;
use crate::send::quality::{FRAME_RATES, Resolution};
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
    /// Use this resolution from the next cast on.
    SetResolution(Resolution),
    /// Use this frame rate from the next cast on.
    SetFps(u32),
    /// Take the cast's sound this way from the next cast on.
    SetSound(Sound),
    /// Whether apps already playing move to the cast's output, from the next cast on.
    SetMovePlaying(bool),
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

pub struct Tray {
    #[cfg(target_os = "macos")]
    main_loop: RefCell<macos::MainLoop>,
    icon: TrayIcon,
    status: MenuItem,
    cast_to: Submenu,
    /// The submenu's entries, with the device each one casts to.
    targets: RefCell<Vec<(MenuItem, String)>>,
    shown: RefCell<Vec<Target>>,
    resolutions: Vec<(CheckMenuItem, Resolution)>,
    frame_rates: Vec<(CheckMenuItem, u32)>,
    sounds: Vec<(CheckMenuItem, Sound)>,
    move_playing: CheckMenuItem,
    end: MenuItem,
    quit: MenuItem,
}

const SEARCHING: &str = "Searching for TVs…";

impl Tray {
    /// Shows the icon with `status` as its first menu line.
    ///
    /// # Errors
    ///
    /// Returns a message if the desktop has no tray.
    pub fn new(
        status: &str,
        (resolution, fps, sound, move_playing): (Resolution, u32, Sound, bool),
    ) -> Result<Self, String> {
        // macOS draws the icon only once the main thread's run loop runs.
        #[cfg(target_os = "macos")]
        let main_loop = macos::MainLoop::start()?;
        let status_item = MenuItem::new(status, false, None);
        let cast_to = Submenu::new("Cast screen to", true);
        cast_to
            .append(&MenuItem::new(SEARCHING, false, None))
            .map_err(|e| e.to_string())?;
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
        let quit = MenuItem::new("Quit Kastio", true, None);
        let menu = Menu::new();
        for item in [
            &status_item as &dyn tray_icon::menu::IsMenuItem,
            &PredefinedMenuItem::separator(),
            &cast_to,
            &resolution_menu,
            &fps_menu,
            &sound_menu,
            &end,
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
            #[cfg(target_os = "macos")]
            main_loop: RefCell::new(main_loop),
            icon: tray,
            status: status_item,
            cast_to,
            resolutions,
            frame_rates,
            sounds,
            move_playing,
            targets: RefCell::new(Vec::new()),
            shown: RefCell::new(Vec::new()),
            end,
            quit,
        })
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

    /// Replaces the "Cast screen to" entries; unchanged lists leave the menu alone.
    pub fn set_targets(&self, targets: &[Target]) {
        if *self.shown.borrow() == targets {
            return;
        }
        while self.cast_to.remove_at(0).is_some() {}
        let mut entries = self.targets.borrow_mut();
        entries.clear();
        if targets.is_empty() {
            let _ = self
                .cast_to
                .append(&MenuItem::new("No TVs found", false, None));
        }
        for target in targets {
            let item = MenuItem::new(&target.label, true, None);
            if self.cast_to.append(&item).is_ok() {
                entries.push((item, target.id.clone()));
            }
        }
        *self.shown.borrow_mut() = targets.to_vec();
    }

    fn target_for(&self, id: &MenuId) -> Option<String> {
        self.targets
            .borrow()
            .iter()
            .find(|(item, _)| item.id() == id)
            .map(|(_, device)| device.clone())
    }

    /// The next menu choice, if any.
    #[must_use]
    pub fn poll(&self) -> Option<Action> {
        #[cfg(target_os = "macos")]
        self.main_loop.borrow_mut().pump();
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
        }
        None
    }
}

/// The macOS main run loop, which draws the menu-bar icon and delivers its
/// clicks. The app's tokio runtime owns the main thread, so the loop is run
/// for a moment on each [`Tray::poll`] instead of forever.
#[cfg(target_os = "macos")]
mod macos {
    use std::time::Duration;

    use winit::application::ApplicationHandler;
    use winit::event::WindowEvent;
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    use winit::platform::pump_events::EventLoopExtPumpEvents;
    use winit::window::WindowId;

    /// Opens no windows; the loop runs only for the menu bar.
    struct Idle;

    impl ApplicationHandler for Idle {
        fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

        fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
    }

    pub struct MainLoop(EventLoop<()>);

    impl MainLoop {
        /// Starts the run loop, as a menu-bar app with no Dock icon. Must be
        /// called on the main thread, before the tray icon is made.
        pub fn start() -> Result<Self, String> {
            let event_loop = EventLoop::builder()
                .with_activation_policy(ActivationPolicy::Accessory)
                .build()
                .map_err(|e| e.to_string())?;
            let mut main_loop = Self(event_loop);
            main_loop.pump();
            Ok(main_loop)
        }

        /// Handles what is waiting, without blocking.
        pub fn pump(&mut self) {
            let _ = self.0.pump_app_events(Some(Duration::ZERO), &mut Idle);
        }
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
