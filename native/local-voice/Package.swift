// swift-tools-version: 6.2
import Foundation
import PackageDescription

func executable(_ name: String) -> Target {
    let usage = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        .appendingPathComponent("\(name)Info.plist")
    return .executableTarget(
        name: name, dependencies: ["LocalVoice"],
        linkerSettings: [
            .unsafeFlags([
                "-Xlinker", "-sectcreate", "-Xlinker", "__TEXT",
                "-Xlinker", "__info_plist", "-Xlinker", usage.path,
            ])
        ]
    )
}

let package = Package(
    name: "LocalVoice",
    platforms: [.macOS(.v26)],
    products: [
        .library(name: "LocalVoice", targets: ["LocalVoice"]),
        .executable(name: "voice-check", targets: ["VoiceCheck"]),
        .executable(name: "voice-stream", targets: ["VoiceStream"]),
    ],
    targets: [
        .target(name: "LocalVoice"),
        executable("VoiceCheck"),
        executable("VoiceStream"),
        .testTarget(name: "LocalVoiceTests", dependencies: ["LocalVoice"]),
    ]
)
