// SPDX-License-Identifier: GPL-3.0-or-later

//! iPads on a USB cable, reached through usbmuxd's command-line tools from
//! libimobiledevice: `idevice_id` lists them, `ideviceinfo` names them and
//! `iproxy` forwards a local port to the receiver app's port on the iPad.
//!
//! usbmuxd lets only the computer open connections to the iPad, so the
//! receiver listens and this side dials (spec: "USB profile"). The trust is
//! the pairing `idevicepair` made.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use kastio_discovery::search::{Device, DeviceKind};

/// The port the iPad app listens on (`UsbProfile.port` in its source).
pub const DEVICE_PORT: u16 = 47001;
/// Prefix of a USB device's id, which is its UDID otherwise.
const ID_PREFIX: &str = "usb:";
/// How long `iproxy` gets to start listening.
const FORWARD_READY: Duration = Duration::from_secs(3);

/// One of the usbmuxd tools. On Windows it runs with no console window, as
/// the app has none and each would otherwise flash one.
fn tool(name: &str) -> Command {
    #[cfg_attr(not(windows), expect(unused_mut, reason = "only Windows sets flags"))]
    let mut command = Command::new(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// The Win32 process creation flag `CREATE_NO_WINDOW`.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// The iPads on USB that usbmuxd knows, paired or not. Empty when the tools
/// are not installed.
#[must_use]
pub fn ipads() -> Vec<Device> {
    let Ok(out) = tool("idevice_id").arg("-l").output() else {
        log::debug!("usb: idevice_id is not installed");
        return Vec::new();
    };
    udids(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .map(|udid| Device {
            id: format!("{ID_PREFIX}{udid}"),
            kind: DeviceKind::UsbIpad,
            name: device_name(&udid).unwrap_or_else(|| "iPad".into()),
            model: info(&udid, "ProductType"),
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            location: format!("usbmux:{udid}"),
        })
        .collect()
}

/// The UDID of a device [`ipads`] returned.
#[must_use]
pub fn udid(device: &Device) -> Option<&str> {
    device.id.strip_prefix(ID_PREFIX)
}

/// One UDID per line of `idevice_id -l`, skipping anything else.
fn udids(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .map(str::to_owned)
        .collect()
}

fn device_name(udid: &str) -> Option<String> {
    info(udid, "DeviceName")
}

/// One `ideviceinfo` key. Fails on an unpaired device.
fn info(udid: &str, key: &str) -> Option<String> {
    let out = tool("ideviceinfo")
        .args(["-u", udid, "-k", key])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (out.status.success() && !text.is_empty()).then(|| text.to_owned())
}

/// A running `iproxy`, killed when dropped.
pub struct Forward {
    child: Child,
    /// The local port that reaches the iPad's [`DEVICE_PORT`].
    pub port: u16,
}

impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Forwards a free local port to `device_port` on the iPad `udid`, and
/// returns once the port accepts connections.
///
/// # Errors
///
/// Returns a message if `iproxy` is missing or does not start listening.
pub fn forward(udid: &str, device_port: u16) -> Result<Forward, String> {
    let port = free_port().map_err(|e| format!("no free local port: {e}"))?;
    let child = tool("iproxy")
        .args(["-u", udid, &format!("{port}:{device_port}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start iproxy (install libusbmuxd): {e}"))?;
    let mut forward = Forward { child, port };
    let deadline = Instant::now() + FORWARD_READY;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    while Instant::now() < deadline {
        if let Ok(Some(status)) = forward.child.try_wait() {
            return Err(format!("iproxy exited: {status}"));
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
            return Ok(forward);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = forward.child.kill();
    Err("iproxy did not start listening".into())
}

/// A local port nothing listens on right now.
fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udids_reads_one_per_line() {
        let text = "429cf3afa7e7fabd74244e0b7675bd4aa4181fba\n00008030-001A2C3E0E68802E\n";
        assert_eq!(
            udids(text),
            [
                "429cf3afa7e7fabd74244e0b7675bd4aa4181fba",
                "00008030-001A2C3E0E68802E"
            ]
        );
    }

    #[test]
    fn udids_skips_messages() {
        assert!(udids("ERROR: Unable to retrieve device list!\n").is_empty());
    }

    #[test]
    fn udid_reads_back_the_id() {
        let device = Device {
            id: "usb:abc123".into(),
            kind: DeviceKind::UsbIpad,
            name: "iPad".into(),
            model: None,
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            location: "usbmux:abc123".into(),
        };
        assert_eq!(udid(&device), Some("abc123"));
    }
}
