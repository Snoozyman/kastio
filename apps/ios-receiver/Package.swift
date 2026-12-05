// swift-tools-version:5.9
// SPDX-License-Identifier: GPL-3.0-or-later

import PackageDescription

// The Rust core, built as a static library for the iPad by
// `cargo xtask ios`.
let rustLib = Context.packageDirectory + "/../../target/aarch64-apple-ios/release"

let package = Package(
    name: "KastioReceiver",
    // The first device is an iPad Air 1, which stops at iOS 12.5.8. Keep to
    // iOS 12 APIs.
    platforms: [.iOS("12.2")],
    products: [
        .library(name: "KastioReceiver", targets: ["KastioReceiver"]),
    ],
    targets: [
        .systemLibrary(name: "CKastio", path: "Sources/CKastio"),
        .target(
            name: "KastioReceiver",
            dependencies: ["CKastio"],
            swiftSettings: [
                .unsafeFlags(["-target", "arm64-apple-ios12.2"]),
            ],
            linkerSettings: [
                .unsafeFlags([
                    "-target", "arm64-apple-ios12.2",
                    "-Xlinker", "-no_fixup_chains",
                    "-L", rustLib,
                ]),
                .linkedLibrary("iconv"),
            ]
        ),
    ],
    swiftLanguageVersions: [.v5]
)
