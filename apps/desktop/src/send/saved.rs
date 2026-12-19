// SPDX-License-Identifier: GPL-3.0-or-later

//! What the sender remembers between casts: each TV cast to, with the SSAP
//! client key it handed out (so it prompts once) and its address (so it is
//! found when the network's search is not answered), the TV used last, and
//! the portal's restore token (so the screen is shared without the dialog
//! next time). TVs can also be renamed, readdressed, forgotten and added by
//! hand in the settings window ([`TvChange`]).
//! Kept in `$XDG_CONFIG_HOME/kastio/sender.json` (`%APPDATA%\Kastio` on
//! Windows), readable only by the user.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::PathBuf;

use kastio_discovery::search::{Device, DeviceKind};
use serde::{Deserialize, Serialize};

use super::quality::{DEFAULT_FPS, FRAME_RATES, Resolution};
use super::{Screen, Sound};

/// The id prefix of a TV added by hand, which has no SSDP `uuid:`.
const MANUAL: &str = "manual:";

/// One TV (or other Kastio device) cast to, or added by hand.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTv {
    /// The name it had when first seen, or the one given in the settings.
    pub name: String,
    /// The SSAP client key it handed out.
    pub client_key: Option<String>,
    /// Its address when last reached.
    #[serde(default)]
    pub host: Option<String>,
    /// What it is: "lg-tv" or "kastio"; missing in files from before
    /// addresses were kept, which are then not offered without a search.
    #[serde(default)]
    pub kind: Option<String>,
    /// A Kastio device's description URL, beside which launches are posted.
    #[serde(default)]
    pub location: Option<String>,
}

/// The name a device kind is saved under.
const fn kind_key(kind: DeviceKind) -> Option<&'static str> {
    match kind {
        DeviceKind::LgTv => Some("lg-tv"),
        DeviceKind::KastioSink => Some("kastio"),
        // Found on the cable each time, never at an address.
        DeviceKind::UsbIpad => None,
    }
}

fn parse_kind(key: &str) -> Option<DeviceKind> {
    match key {
        "lg-tv" => Some(DeviceKind::LgTv),
        "kastio" => Some(DeviceKind::KastioSink),
        _ => None,
    }
}

impl SavedTv {
    /// The device this entry stands for, if it has an address and a kind.
    fn device(&self, id: &str) -> Option<Device> {
        let kind = parse_kind(self.kind.as_deref()?)?;
        let host: IpAddr = self.host.as_deref()?.parse().ok()?;
        let location = match kind {
            // SSAP needs only the address.
            DeviceKind::LgTv => String::new(),
            _ => self.location.clone()?,
        };
        Some(Device {
            id: id.to_owned(),
            kind,
            name: self.name.clone(),
            model: None,
            host,
            location,
        })
    }
}

/// A change to the saved TVs, made in the settings window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvChange {
    Rename {
        id: String,
        name: String,
    },
    Readdress {
        id: String,
        host: IpAddr,
    },
    Forget {
        id: String,
    },
    /// An LG TV added by hand, by its address.
    Add {
        name: String,
        host: IpAddr,
    },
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

    /// Remembers `device` after it was reached: its address, kind and
    /// description, under its id. A name given in the settings is kept;
    /// an iPad is not saved, as it is found on the cable.
    pub fn remember(&mut self, device: &Device) {
        let Some(kind) = kind_key(device.kind) else {
            return;
        };
        let entry = self
            .tvs
            .entry(device.id.clone())
            .or_insert_with(|| SavedTv {
                name: device.name.clone(),
                ..SavedTv::default()
            });
        entry.host = Some(device.host.to_string());
        entry.kind = Some(kind.into());
        entry.location = (device.kind == DeviceKind::KastioSink).then(|| device.location.clone());
    }

    /// The saved devices that have an address, to try when a search does
    /// not find them.
    #[must_use]
    pub fn devices(&self) -> Vec<Device> {
        self.tvs
            .iter()
            .filter_map(|(id, tv)| tv.device(id))
            .collect()
    }

    /// The SSAP client key for `device`: its own, else that of another
    /// saved LG TV at the same address (one added by hand and later found
    /// by a search is the same TV under two ids), so the TV asks only once.
    #[must_use]
    pub fn client_key_for(&self, device: &Device) -> Option<String> {
        if let Some(key) = self.tvs.get(&device.id).and_then(|t| t.client_key.clone()) {
            return Some(key);
        }
        let host = device.host.to_string();
        self.tvs
            .values()
            .filter(|t| t.kind.as_deref() == Some("lg-tv") && t.host.as_deref() == Some(&host))
            .find_map(|t| t.client_key.clone())
    }

    /// Applies a change from the settings window.
    pub fn change_tv(&mut self, change: TvChange) {
        match change {
            TvChange::Rename { id, name } => {
                if let Some(tv) = self.tvs.get_mut(&id) {
                    tv.name = name;
                }
            }
            TvChange::Readdress { id, host } => {
                if let Some(tv) = self.tvs.get_mut(&id) {
                    if let (Some(old), Some(location)) = (tv.host.as_deref(), tv.location.as_mut())
                    {
                        *location = location.replacen(old, &host.to_string(), 1);
                    }
                    tv.host = Some(host.to_string());
                    // Saved before kinds were: only LG TVs were saved then.
                    if tv.kind.is_none() {
                        tv.kind = kind_key(DeviceKind::LgTv).map(Into::into);
                    }
                }
            }
            TvChange::Forget { id } => {
                self.tvs.remove(&id);
                if self.last.as_deref() == Some(id.as_str()) {
                    self.last = None;
                }
            }
            TvChange::Add { name, host } => {
                // Already saved at that address: keep it, and its pairing.
                let at = host.to_string();
                if self
                    .tvs
                    .values()
                    .any(|tv| tv.host.as_deref() == Some(at.as_str()))
                {
                    return;
                }
                self.tvs.insert(
                    format!("{MANUAL}{host}"),
                    SavedTv {
                        name,
                        host: Some(host.to_string()),
                        kind: kind_key(DeviceKind::LgTv).map(Into::into),
                        ..SavedTv::default()
                    },
                );
            }
        }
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
                host: Some("192.168.1.120".into()),
                kind: Some("lg-tv".into()),
                location: None,
            },
        );
        let json = serde_json::to_vec(&saved).expect("json");
        assert_eq!(
            serde_json::from_slice::<Saved>(&json).expect("parse"),
            saved
        );
    }

    fn tv(id: &str, host: [u8; 4]) -> Device {
        Device {
            id: id.into(),
            kind: DeviceKind::LgTv,
            name: "Living room".into(),
            model: None,
            host: IpAddr::from(host),
            location: "http://x/".into(),
        }
    }

    #[test]
    fn a_tv_saved_before_addresses_were_kept_is_not_offered() {
        let saved: Saved =
            serde_json::from_str(r#"{"tvs":{"uuid:tv":{"name":"TV","client_key":"k"}}}"#)
                .expect("parse");
        assert!(saved.devices().is_empty());
    }

    #[test]
    fn a_reached_tv_is_offered_again_at_its_address() {
        let mut saved = Saved::default();
        saved.remember(&tv("uuid:tv", [192, 168, 1, 120]));
        let hosts: Vec<_> = saved.devices().iter().map(|d| d.host).collect();
        assert_eq!(hosts, vec![IpAddr::from([192, 168, 1, 120])]);
    }

    #[test]
    fn remembering_keeps_a_name_given_in_the_settings() {
        let mut saved = Saved::default();
        saved.remember(&tv("uuid:tv", [192, 168, 1, 120]));
        saved.change_tv(TvChange::Rename {
            id: "uuid:tv".into(),
            name: "Bedroom".into(),
        });
        saved.remember(&tv("uuid:tv", [192, 168, 1, 121]));
        assert_eq!(saved.tvs["uuid:tv"].name, "Bedroom");
    }

    #[test]
    fn an_ipad_is_not_remembered() {
        let mut saved = Saved::default();
        saved.remember(&Device {
            kind: DeviceKind::UsbIpad,
            ..tv("usb:ipad", [127, 0, 0, 1])
        });
        assert!(saved.tvs.is_empty());
    }

    #[test]
    fn adding_a_tv_saved_at_that_address_keeps_the_saved_one() {
        let mut saved = Saved::default();
        saved.remember(&tv("uuid:tv", [192, 168, 1, 120]));
        if let Some(tv) = saved.tvs.get_mut("uuid:tv") {
            tv.client_key = Some("key".into());
        }
        let before = saved.clone();
        saved.change_tv(TvChange::Add {
            name: "LG TV".into(),
            host: IpAddr::from([192, 168, 1, 120]),
        });
        assert_eq!(saved, before);
    }

    #[test]
    fn a_tv_added_by_hand_is_offered_as_an_lg_tv() {
        let mut saved = Saved::default();
        saved.change_tv(TvChange::Add {
            name: "Living room".into(),
            host: IpAddr::from([192, 168, 1, 120]),
        });
        let kinds: Vec<_> = saved.devices().iter().map(|d| d.kind).collect();
        assert_eq!(kinds, vec![DeviceKind::LgTv]);
    }

    #[test]
    fn a_tv_added_by_hand_shares_the_pairing_of_the_same_tv_found_by_search() {
        let mut saved = Saved::default();
        saved.remember(&tv("uuid:tv", [192, 168, 1, 120]));
        if let Some(found) = saved.tvs.get_mut("uuid:tv") {
            found.client_key = Some("key".into());
        }
        let by_hand = tv("manual:192.168.1.120", [192, 168, 1, 120]);
        assert_eq!(saved.client_key_for(&by_hand).as_deref(), Some("key"));
    }

    #[test]
    fn readdressing_a_kastio_device_moves_its_description_too() {
        let mut saved = Saved::default();
        saved.remember(&Device {
            kind: DeviceKind::KastioSink,
            location: "http://192.168.1.5:8080/description.xml".into(),
            ..tv("uuid:desk", [192, 168, 1, 5])
        });
        saved.change_tv(TvChange::Readdress {
            id: "uuid:desk".into(),
            host: IpAddr::from([192, 168, 1, 6]),
        });
        assert_eq!(
            saved.tvs["uuid:desk"].location.as_deref(),
            Some("http://192.168.1.6:8080/description.xml")
        );
    }

    #[test]
    fn a_tv_saved_before_addresses_were_kept_is_offered_once_given_one() {
        let mut saved = Saved::default();
        saved.tvs.insert(
            "uuid:tv".into(),
            SavedTv {
                name: "LG".into(),
                client_key: Some("key".into()),
                ..SavedTv::default()
            },
        );
        saved.change_tv(TvChange::Readdress {
            id: "uuid:tv".into(),
            host: IpAddr::from([192, 168, 1, 120]),
        });
        let devices = saved.devices();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].kind, DeviceKind::LgTv);
        assert_eq!(devices[0].host, IpAddr::from([192, 168, 1, 120]));
    }

    #[test]
    fn forgetting_the_last_tv_clears_it_as_the_default() {
        let mut saved = Saved {
            last: Some("uuid:tv".into()),
            ..Saved::default()
        };
        saved.remember(&tv("uuid:tv", [192, 168, 1, 120]));
        saved.change_tv(TvChange::Forget {
            id: "uuid:tv".into(),
        });
        assert_eq!(saved.last, None);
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
