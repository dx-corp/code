// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "DesktopPerception",
    platforms: [.macOS(.v15)],
    products: [
        .library(name: "DesktopPerception", targets: ["DesktopPerception"]),
        .executable(name: "dex-perception", targets: ["DexPerception"]),
        .executable(name: "perception-bench", targets: ["PerceptionBench"]),
    ],
    targets: [
        .target(name: "DesktopPerception", swiftSettings: [.swiftLanguageMode(.v5)]),
        .executableTarget(
            name: "DexPerception", dependencies: ["DesktopPerception"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
        .executableTarget(
            name: "PerceptionBench", dependencies: ["DesktopPerception"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
        .testTarget(
            name: "DesktopPerceptionTests", dependencies: ["DesktopPerception"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
    ]
)
