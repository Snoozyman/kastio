// SPDX-License-Identifier: GPL-3.0-or-later

//! What the sender remembers between casts: the SSAP client key each TV
//! handed out (so it prompts once), the TV used last, and the portal's
//! restore token (so the screen is shared without the dialog next time).
//! Kept in `$XDG_CONFIG_HOME/kastio/sender.json` (`%APPDATA%\Kastio` on
//! Windows), readable only by the user.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::quality::{DEFAULT_FPS, FRAME_RATES, Resolution};
use super::{Screen, Sound};

/// One TV the user has allowed this sender on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTv {
    /// The name it had when last seen.
    pub name: String,
    /// The SSAP client key it handed out.
    pub client_key: Option<String>,
}

/// Everything remembered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// By device id (the SSDP `uuid:`).
    #[serde(default)]
    pub tvs: BTreeMap<String, SavedTv>,
    /// The device cast to last.
    #[serde(default)]
    pub last: Option<String>,
    /// The ScreenCast portal's restore token for mirroring a screen.
    #[serde(default)]
    pub restore_token: Option<String>,
    /// Its restore token for extending to a new display.
    #[serde(default)]
    pub extend_restore_token: Option<String>,
    /// Mirror or extend, as its key ("extend").
    #[serde(default)]
    pub screen: Option<String>,
    /// The resolution picked in the tray, as its key ("720p").
    #[serde(default)]
    pub resolution: Option<String>,
    /// The frame rate picked in the tray.
    #[serde(default)]
    pub fps: Option<u32>,
    /// Where the cast's sound comes from, as its key ("output").
    #[serde(default)]
    pub sound: Option<String>,
    /// Whether apps already playing move to the cast's output device.
    #[serde(default)]
    pub move_playing: Option<bool>,
    /// Whether to look for a newer release once a day.
    #[serde(default)]
    pub check_updates: Option<bool>,
    /// When the last update check ran, in Unix seconds.
    #[serde(default)]
    pub update_checked: Option<u64>,
    /// The latest release that check found.
    #[serde(default)]
    pub latest_release: Option<String>,
}

/// `%APPDATA%\Kastio\sender.json` on Windows, whose profile folder is the
/// user's alone.
#[cfg(windows)]
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())?;
    Some(base.join("Kastio").join("sender.json"))
}

#[cfg(not(windows))]
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("kastio").join("sender.json"))
}

impl Saved {
    /// The saved resolution, or the default for a missing or unknown one.
    #[must_use]
    pub fn resolution(&self) -> Resolution {
        self.resolution
            .as_deref()
            .and_then(Resolution::parse)
            .unwrap_or_default()
    }

    /// The saved frame rate, or the default for a missing or unsupported one.
    #[must_use]
    pub fn fps(&self) -> u32 {
        self.fps
            .filter(|fps| FRAME_RATES.contains(fps))
            .unwrap_or(DEFAULT_FPS)
    }

    /// The saved screen choice, or mirroring for a missing or unknown one.
    #[must_use]
    pub fn screen(&self) -> Screen {
        self.screen
            .as_deref()
            .and_then(Screen::parse)
            .unwrap_or_default()
    }

    /// The portal's restore token for `screen`: each choice is a different
    /// kind of source, so each keeps its own.
    pub fn restore_token_for(&mut self, screen: Screen) -> &mut Option<String> {
        match screen {
            Screen::Mirror => &mut self.restore_token,
            Screen::Extend => &mut self.extend_restore_token,
        }
    }

    /// The saved sound choice, or the default for a missing or unknown one.
    #[must_use]
    pub fn sound(&self) -> Sound {
        self.sound
            .as_deref()
            .and_then(Sound::parse)
            .unwrap_or_default()
    }

    /// Whether apps already playing move to the cast; on unless turned off.
    #[must_use]
    pub fn move_playing(&self) -> bool {
        self.move_playing.unwrap_or(true)
    }

    /// Whether to look for updates; on unless turned off.
    #[must_use]
    pub fn check_updates(&self) -> bool {
        self.check_updates.unwrap_or(true)
    }

    /// What was saved, or nothing if the file is missing or unreadable.
    #[must_use]
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes the file; failures are reported, not fatal: the next cast prompts again.
    pub fn store(&self) {
        let Some(path) = path() else { return };
        if let Err(e) = write(&path, self) {
            log::warn!("cast: cannot save {}: {e}", path.display());
        }
    }
}

fn write(path: &std::path::Path, saved: &Saved) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(saved).map_err(std::io::Error::other)?;
    let partial = path.with_extension("json.partial");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&partial)?;
    file.write_all(&json)?;
    file.sync_all()?;
    std::fs::rename(partial, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_round_trips_through_json() {
        let mut saved = Saved {
            last: Some("uuid:tv".into()),
            restore_token: Some("token".into()),
            ..Saved::default()
        };
        saved.tvs.insert(
            "uuid:tv".into(),
            SavedTv {
                name: "Living room".into(),
                client_key: Some("key".into()),
            },
        );
        let json = serde_json::to_vec(&saved).expect("json");
        assert_eq!(
            serde_json::from_slice::<Saved>(&json).expect("parse"),
            saved
        );
    }

    #[test]
    fn extending_keeps_its_own_restore_token() {
        let mut saved = Saved {
            restore_token: Some("mirror".into()),
            ..Saved::default()
        };
        *saved.restore_token_for(Screen::Extend) = Some("extend".into());
        assert_eq!(saved.restore_token.as_deref(), Some("mirror"));
    }

    #[test]
    fn an_unknown_screen_reads_as_mirror() {
        let saved = Saved {
            screen: Some("span".into()),
            ..Saved::default()
        };
        assert_eq!(saved.screen(), Screen::Mirror);
    }

    #[test]
    fn saved_reads_an_empty_object() {
        assert_eq!(
            serde_json::from_str::<Saved>("{}").expect("parse"),
            Saved::default()
        );
    }
}
