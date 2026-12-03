// SPDX-License-Identifier: GPL-3.0-or-later

//! On macOS, compiles the ScreenCaptureKit helper (`macos/capture/main.swift`)
//! with `swiftc` into `OUT_DIR` and tells `send::capture` where it is.
//! Packages put it next to the `kastio` binary instead, which is looked at
//! first. Other platforms build nothing.

use std::path::PathBuf;
use std::process::Command;

const SOURCE: &str = "macos/capture/main.swift";
const HELPER: &str = "kastio-capture";
/// ScreenCaptureKit's system sound needs macOS 13.
const MIN_MACOS: &str = "13.0";

fn main() -> Result<(), String> {
    println!("cargo::rerun-if-changed={SOURCE}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return Ok(());
    }
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        other => return Err(format!("no Swift target for {other:?}")),
    };
    // Built into OUT_DIR, whose place inside target/ differs between cargo
    // versions; the binary gets the path at compile time.
    let out = PathBuf::from(std::env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let helper = out.join(HELPER);
    println!("cargo::rustc-env=KASTIO_CAPTURE_BUILT={}", helper.display());
    let optimise = if std::env::var("PROFILE").as_deref() == Ok("release") {
        "-O"
    } else {
        "-Onone"
    };
    let status = Command::new("xcrun")
        .args(["swiftc", optimise, "-swift-version", "5", "-target"])
        .arg(format!("{arch}-apple-macos{MIN_MACOS}"))
        .arg("-o")
        .arg(&helper)
        .arg(SOURCE)
        .status()
        .map_err(|e| format!("cannot run swiftc (install the Xcode command-line tools): {e}"))?;
    if !status.success() {
        return Err(format!("swiftc failed to build {HELPER}: {status}"));
    }
    Ok(())
}
