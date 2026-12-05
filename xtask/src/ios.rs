// SPDX-License-Identifier: MIT OR Apache-2.0

//! `cargo xtask ios`: the iPad receiver as an unsigned-for-store `.ipa` in
//! `dist/ios`, built with xtool on Linux or a Mac.
//!
//! The Rust core is built as a static library for `aarch64-apple-ios` (only
//! the static library: linking a `cdylib` would need Apple's linker), then
//! `xtool dev build --ipa` builds `apps/ios-receiver` against it. Install it
//! with `xtool install dist/ios/Kastio.ipa`.
//!
//! The app is a debug build on purpose: an optimised build inlines calls into
//! newer Swift runtime entry points (a `SetAlgebra` initialiser behind
//! `DispatchQueue(label:)`) that iOS 12's runtime lacks, and crashes at launch
//! on the iPad Air 1 (2026-12-05).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::{Result, root, run};

const TARGET: &str = "aarch64-apple-ios";
/// The first device is an iPad Air 1, which stops at iOS 12.5.8;
/// `Package.swift` targets the same.
const MIN_IOS: &str = "12.2";
/// Where `xtool setup` unpacks the Darwin SDK on Linux.
const XTOOL_SDK: &str = ".swiftpm/swift-sdks/darwin.artifactbundle/Developer/Platforms/iPhoneOS.platform/Developer/SDKs/iPhoneOS.sdk";

pub fn ios() -> Result {
    let mut rust = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    rust.args([
        "rustc",
        "-p",
        "kastio-ffi",
        "--release",
        "--target",
        TARGET,
        "--crate-type",
        "staticlib",
    ])
    .env("IPHONEOS_DEPLOYMENT_TARGET", MIN_IOS)
    .current_dir(root());
    if let Some(sdk) = ios_sdk() {
        rust.env("SDKROOT", sdk);
    }
    run(&mut rust)?;

    let app = root().join("apps/ios-receiver");
    run(Command::new("xtool")
        .args(["dev", "build", "--ipa"])
        .current_dir(&app))?;
    let dist = root().join("dist/ios");
    fs::create_dir_all(&dist)?;
    let ipa = dist.join("Kastio.ipa");
    fs::copy(app.join("xtool/KastioReceiver.ipa"), &ipa)?;
    eprintln!("wrote {}", ipa.display());
    Ok(())
}

/// The iPhoneOS SDK: `SDKROOT` if set, xtool's copy on Linux, or Xcode's.
fn ios_sdk() -> Option<PathBuf> {
    if let Some(sdk) = env::var_os("SDKROOT") {
        return Some(sdk.into());
    }
    let xtool = env::var_os("HOME").map(|home| PathBuf::from(home).join(XTOOL_SDK));
    if let Some(sdk) = xtool.filter(|p| p.exists()) {
        return Some(sdk);
    }
    let out = Command::new("xcrun")
        .args(["--sdk", "iphoneos", "--show-sdk-path"])
        .output()
        .ok()?;
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim();
    (out.status.success() && !path.is_empty()).then(|| PathBuf::from(path))
}
