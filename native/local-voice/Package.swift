// swift-tools-version: 6.2
import Foundation
import PackageDescription

let usage = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
    .appendingPathComponent("VoiceCheckInfo.plist")

let package = Package(
    name: "LocalVoice",
    platforms: [.macOS(.v26)],
    products: [
        .library(name: "LocalVoice", targets: ["LocalVoice"]),
        .executable(name: "voice-check", targets: ["VoiceCheck"]),
    ],
    targets: [
        .target(name: "LocalVoice"),
        .executableTarget(
            name: "VoiceCheck", dependencies: ["LocalVoice"],
            linkerSettings: [
                .unsafeFlags([
                    "-Xlinker", "-sectcreate", "-Xlinker", "__TEXT",
                    "-Xlinker", "__info_plist", "-Xlinker", usage.path,
                ])
            ]
        ),
        .testTarget(name: "LocalVoiceTests", dependencies: ["LocalVoice"]),
    ]
)
