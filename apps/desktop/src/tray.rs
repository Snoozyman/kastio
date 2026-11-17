// SPDX-License-Identifier: GPL-3.0-or-later

//! The tray icon while the app runs in the background: a status line, End
//! cast and Quit. On Linux it is a StatusNotifierItem over D-Bus (KDE shows
//! these natively; GNOME needs the AppIndicator extension).

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

/// Rendered by `apps/assets/render.sh` from `icon.svg`.
const ICON_RGBA: &[u8] = include_bytes!("../assets/tray-64.rgba");
const ICON_SIZE: u32 = 64;

/// What the user picked in the tray menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    EndCast,
    Quit,
}

pub struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    end: MenuItem,
    quit: MenuItem,
}

impl Tray {
    /// Shows the icon with `status` as its first menu line.
    ///
    /// # Errors
    ///
    /// Returns a message if the desktop has no tray.
    pub fn new(status: &str) -> Result<Self, String> {
        let status_item = MenuItem::new(status, false, None);
        let end = MenuItem::new("End cast", false, None);
        let quit = MenuItem::new("Quit Kastio", true, None);
        let menu = Menu::new();
        for item in [
            &status_item as &dyn tray_icon::menu::IsMenuItem,
            &PredefinedMenuItem::separator(),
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
            end,
            quit,
        })
    }

    pub fn set_status(&self, text: &str) {
        self.status.set_text(text);
        let _ = self.icon.set_tooltip(Some(text));
    }

    /// End cast is only offered while a cast runs.
    pub fn set_casting(&self, casting: bool) {
        self.end.set_enabled(casting);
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
        }
        None
    }
}
