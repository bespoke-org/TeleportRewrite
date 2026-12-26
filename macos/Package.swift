// swift-tools-version: 6.2

import PackageDescription

// Ad hoc hardened apps cannot load a non-system framework without a signing team.
let updates = Context.environment["TP_ENABLE_SPARKLE"] == "1"

let package = Package(
    name: "TeleportMenuBar",
    platforms: [.macOS(.v26)],
    traits: ["TP_ENABLE_SPARKLE", .default(enabledTraits: updates ? ["TP_ENABLE_SPARKLE"] : [])],
    dependencies: [
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.11.1")
    ],
    targets: [
        .target(name: "DaemonClient"),
        .executableTarget(
            name: "TeleportMenuBar",
            dependencies: [
                "DaemonClient",
                .product(
                    name: "Sparkle", package: "Sparkle",
                    condition: .when(traits: ["TP_ENABLE_SPARKLE"])),
            ],
            path: "Sources/App",
            swiftSettings: [.defaultIsolation(MainActor.self)]
        ),
        .testTarget(
            name: "TeleportMenuBarTests", dependencies: ["DaemonClient", "TeleportMenuBar"],
            path: "Tests"),
    ]
)
