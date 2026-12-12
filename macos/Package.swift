// swift-tools-version: 6.2

import PackageDescription

let package = Package(
    name: "TeleportMenuBar",
    platforms: [.macOS(.v26)],
    targets: [
        .target(name: "DaemonClient"),
        .executableTarget(
            name: "TeleportMenuBar",
            dependencies: ["DaemonClient"],
            path: "Sources/App",
            swiftSettings: [.defaultIsolation(MainActor.self)]
        ),
        .testTarget(
            name: "TeleportMenuBarTests", dependencies: ["DaemonClient", "TeleportMenuBar"],
            path: "Tests"),
    ]
)
