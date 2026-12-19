// SPDX-License-Identifier: GPL-3.0-or-later

//! The devices to offer: what the network's search finds, the iPads on the
//! USB cable, and the TVs saved in `sender.json` that the search did not
//! find but that answer at their saved address. The last keeps a TV usable
//! when the network drops the multicast search (an IGMP-snooping switch, a
//! TV that stops answering it) while its own port still works.

use std::net::SocketAddr;
use std::time::Duration;

use kastio_discovery::search::{self, Device, DeviceKind};
use kastio_discovery::ssap;

use super::saved::Saved;
use super::usb;

/// How long a saved device gets to accept a connection.
const ANSWER_WAIT: Duration = Duration::from_millis(800);

/// Searches for `duration` and adds the iPads and the saved devices that
/// answer. A search that cannot run is logged, and the rest still found.
pub async fn find(duration: Duration) -> Vec<Device> {
    let (found, ipads) = tokio::join!(
        search::scan(duration),
        tokio::task::spawn_blocking(usb::ipads)
    );
    let found = found.unwrap_or_else(|e| {
        log::warn!("discovery: the search failed: {e}");
        Vec::new()
    });
    let mut saved = Saved::load();
    if follow_moves(&mut saved, &found) {
        saved.store();
    }
    let mut tries = tokio::task::JoinSet::new();
    for (order, device) in missing(&found, saved.devices()).into_iter().enumerate() {
        tries.spawn(async move { (order, answers(&device).await.then_some(device)) });
    }
    let mut answered: Vec<_> = tries
        .join_all()
        .await
        .into_iter()
        .filter_map(|(order, device)| Some((order, device?)))
        .collect();
    answered.sort_by_key(|(order, _)| *order);
    let mut devices = found;
    for (_, device) in answered {
        log::info!(
            "discovery: {} answered at its saved address {}",
            device.name,
            device.host
        );
        devices.push(device);
    }
    devices.extend(ipads.unwrap_or_default());
    devices
}

/// Notes the new address of each saved device the search found elsewhere;
/// whether any moved.
fn follow_moves(saved: &mut Saved, found: &[Device]) -> bool {
    let mut moved = false;
    for device in found {
        let at = device.host.to_string();
        let known = saved
            .tvs
            .get(&device.id)
            .is_some_and(|tv| tv.kind.is_some() && tv.host.as_deref() != Some(at.as_str()));
        if known {
            saved.remember(device);
            moved = true;
        }
    }
    moved
}

/// The saved devices the search did not find, by id or by address, one
/// per address (a TV saved by the search and again by hand is one TV).
fn missing(found: &[Device], saved: Vec<Device>) -> Vec<Device> {
    let mut missing: Vec<Device> = Vec::new();
    for s in saved {
        let known = found
            .iter()
            .chain(&missing)
            .any(|f| f.id == s.id || f.host == s.host);
        if !known {
            missing.push(s);
        }
    }
    missing
}

/// Whether `device` accepts a connection where it would be cast to: an LG
/// TV's SSAP port, a Kastio device's description server.
async fn answers(device: &Device) -> bool {
    let Some(address) = control_address(device) else {
        return false;
    };
    matches!(
        tokio::time::timeout(ANSWER_WAIT, tokio::net::TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

fn control_address(device: &Device) -> Option<SocketAddr> {
    match device.kind {
        DeviceKind::LgTv => Some(SocketAddr::new(device.host, ssap::PORT)),
        DeviceKind::KastioSink => {
            let rest = device.location.strip_prefix("http://")?;
            let authority = rest.split('/').next()?;
            let port = authority.rsplit_once(':')?.1.parse().ok()?;
            Some(SocketAddr::new(device.host, port))
        }
        DeviceKind::UsbIpad => None,
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    fn device(id: &str, host: [u8; 4]) -> Device {
        Device {
            id: id.into(),
            kind: DeviceKind::LgTv,
            name: "TV".into(),
            model: None,
            host: IpAddr::from(host),
            location: String::new(),
        }
    }

    #[test]
    fn a_saved_tv_the_search_missed_is_tried() {
        let tried = missing(&[], vec![device("uuid:tv", [192, 168, 1, 120])]);
        assert_eq!(tried.len(), 1);
    }

    #[test]
    fn a_saved_tv_the_search_found_is_not_tried_again() {
        let found = [device("uuid:tv", [192, 168, 1, 121])];
        assert!(missing(&found, vec![device("uuid:tv", [192, 168, 1, 120])]).is_empty());
    }

    #[test]
    fn a_tv_added_by_hand_is_not_offered_twice_when_the_search_finds_it() {
        let found = [device("uuid:tv", [192, 168, 1, 120])];
        let by_hand = device("manual:192.168.1.120", [192, 168, 1, 120]);
        assert!(missing(&found, vec![by_hand]).is_empty());
    }

    #[test]
    fn a_tv_saved_twice_at_one_address_is_tried_once() {
        let by_search = device("uuid:tv", [192, 168, 1, 120]);
        let by_hand = device("manual:192.168.1.120", [192, 168, 1, 120]);
        assert_eq!(missing(&[], vec![by_search.clone(), by_hand]), [by_search]);
    }

    #[test]
    fn an_lg_tv_is_tried_on_its_ssap_port() {
        assert_eq!(
            control_address(&device("uuid:tv", [192, 168, 1, 120])),
            Some(SocketAddr::from(([192, 168, 1, 120], 3001)))
        );
    }

    #[test]
    fn a_kastio_device_is_tried_on_its_description_port() {
        let desk = Device {
            kind: DeviceKind::KastioSink,
            location: "http://192.168.1.5:41234/description.xml".into(),
            ..device("uuid:desk", [192, 168, 1, 5])
        };
        assert_eq!(
            control_address(&desk),
            Some(SocketAddr::from(([192, 168, 1, 5], 41234)))
        );
    }

    #[test]
    fn a_moved_tv_is_noted_at_its_new_address() {
        let mut saved = Saved::default();
        saved.remember(&device("uuid:tv", [192, 168, 1, 120]));
        let moved = follow_moves(&mut saved, &[device("uuid:tv", [192, 168, 1, 121])]);
        assert_eq!(
            (moved, saved.tvs["uuid:tv"].host.as_deref()),
            (true, Some("192.168.1.121"))
        );
    }

    #[test]
    fn a_tv_never_cast_to_is_not_saved_by_a_search() {
        let mut saved = Saved::default();
        let moved = follow_moves(&mut saved, &[device("uuid:tv", [192, 168, 1, 120])]);
        assert!(!moved && saved.tvs.is_empty());
    }
}
