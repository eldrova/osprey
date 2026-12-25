// swift-tools-version: 6.2
import Foundation
import PackageDescription

// apps/macos/Package.swift, so the workspace root is three levels up. `scripts/build-macos.sh`
// builds the matching libosprey_ffi.a first. Each configuration looks only in its own profile
// folder, so a release app can never pick up the debug library.
let root = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent()
    .deletingLastPathComponent()
    .deletingLastPathComponent()
    .path

let package = Package(
    name: "Osprey",
    platforms: [.macOS(.v15)],
    targets: [
        .systemLibrary(name: "COsprey", path: "Sources/COsprey"),
        .executableTarget(
            name: "Osprey",
            dependencies: ["COsprey"],
            swiftSettings: [
                .defaultIsolation(MainActor.self),
                .enableUpcomingFeature("NonisolatedNonsendingByDefault"),
                .enableUpcomingFeature("InferIsolatedConformances"),
            ],
            linkerSettings: [
                .unsafeFlags(["-L", "\(root)/target/debug"], .when(configuration: .debug)),
                .unsafeFlags(["-L", "\(root)/target/release"], .when(configuration: .release)),
                // From `--print native-static-libs`, like crates/osprey-ffi/tests/c_smoke.rs.
                .linkedLibrary("osprey_ffi"),
                .linkedLibrary("iconv"),
            ]
        ),
        .testTarget(
            name: "OspreyTests",
            dependencies: ["Osprey"],
            swiftSettings: [.defaultIsolation(MainActor.self)]
        ),
    ]
)
