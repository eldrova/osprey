// swift-tools-version: 6.2
import Foundation
import PackageDescription

// apps/macos/Package.swift, so the workspace root is three levels up. `scripts/build-macos.sh`
// builds the matching libm2w_ffi.a first. Each configuration looks only in its own profile
// folder, so a release app can never pick up the debug library.
let root = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent()
    .deletingLastPathComponent()
    .deletingLastPathComponent()
    .path

let package = Package(
    name: "Mac2Windows",
    platforms: [.macOS(.v15)],
    targets: [
        .systemLibrary(name: "CM2W", path: "Sources/CM2W"),
        .executableTarget(
            name: "Mac2Windows",
            dependencies: ["CM2W"],
            swiftSettings: [
                .defaultIsolation(MainActor.self),
                .enableUpcomingFeature("NonisolatedNonsendingByDefault"),
                .enableUpcomingFeature("InferIsolatedConformances"),
            ],
            linkerSettings: [
                .unsafeFlags(["-L", "\(root)/target/debug"], .when(configuration: .debug)),
                .unsafeFlags(["-L", "\(root)/target/release"], .when(configuration: .release)),
                // From `--print native-static-libs`, like crates/m2w-ffi/tests/c_smoke.rs.
                .linkedLibrary("m2w_ffi"),
                .linkedLibrary("iconv"),
            ]
        ),
        .testTarget(
            name: "Mac2WindowsTests",
            dependencies: ["Mac2Windows"],
            swiftSettings: [.defaultIsolation(MainActor.self)]
        ),
    ]
)
