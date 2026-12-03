// SPDX-License-Identifier: GPL-3.0-or-later

//! The tray icon while the app runs in the background: a status line, a
//! "Cast screen to" submenu with the TVs found on the network, End cast and
//! Quit. On Linux it is a StatusNotifierItem over D-Bus (KDE shows these
//! natively; GNOME needs the AppIndicator extension).

use std::cell::RefCell;

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// Rendered by `apps/assets/render.sh` from `icon.svg`.
const ICON_RGBA: &[u8] = include_bytes!("../assets/tray-64.rgba");
const ICON_SIZE: u32 = 64;

/// What the user picked in the tray menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Cast this screen to the device with this id.
    CastTo(String),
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
    icon: TrayIcon,
    status: MenuItem,
    cast_to: Submenu,
    /// The submenu's entries, with the device each one casts to.
    targets: RefCell<Vec<(MenuItem, String)>>,
    shown: RefCell<Vec<Target>>,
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
    pub fn new(status: &str) -> Result<Self, String> {
        let status_item = MenuItem::new(status, false, None);
        let cast_to = Submenu::new("Cast screen to", true);
        cast_to
            .append(&MenuItem::new(SEARCHING, false, None))
            .map_err(|e| e.to_string())?;
        let end = MenuItem::new("End cast", false, None);
        let quit = MenuItem::new("Quit Kastio", true, None);
        let menu = Menu::new();
        for item in [
            &status_item as &dyn tray_icon::menu::IsMenuItem,
            &PredefinedMenuItem::separator(),
            &cast_to,
            &end,
            &quit,
        ] {
            menu.append(item).map_err(|e| e.to_string())?;
        }
        let icon =
            Icon::from_rgba(ICON_RGBA.to_vec(), ICON_SIZE, ICON_SIZE).map_err(|e| e.to_string())?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_title("Kastio")
            .with_tooltip(status)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            icon: tray,
            status: status_item,
            cast_to,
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
        }
        None
    }
}
