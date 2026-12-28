// swift-tools-version: 6.2

import PackageDescription

// The release build and updater tests supply the same static framework.
let sparkle = Context.environment["TP_SPARKLE_DIR"]
let flags: [SwiftSetting] =
    sparkle.map { [.define("TP_ENABLE_SPARKLE"), .unsafeFlags(["-F", $0])] } ?? []
let links: [LinkerSetting] =
    sparkle.map {
        [.linkedLibrary("compression"), .unsafeFlags(["-F", $0, "-Xlinker", "-ObjC"])]
    } ?? []

let package = Package(
    name: "TeleportMenuBar",
    platforms: [.macOS(.v26)],
    targets: [
        .target(name: "DaemonClient"),
        .executableTarget(
            name: "TeleportMenuBar", dependencies: ["DaemonClient"], path: "Sources/App",
            swiftSettings: [.defaultIsolation(MainActor.self)] + flags, linkerSettings: links
        ),
        .testTarget(
            name: "TeleportMenuBarTests", dependencies: ["DaemonClient", "TeleportMenuBar"],
            path: "Tests", swiftSettings: flags, linkerSettings: links),
    ]
)
