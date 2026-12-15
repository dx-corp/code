// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "EvidenceWindow",
    platforms: [.macOS(.v15)],
    products: [.executable(name: "dex-evidence", targets: ["EvidenceWindow"])],
    targets: [.executableTarget(name: "EvidenceWindow", swiftSettings: [.swiftLanguageMode(.v5)])]
)
