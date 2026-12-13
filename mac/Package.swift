// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "PandaemonMac",
    platforms: [.macOS(.v13)],
    products: [.executable(name: "PandaemonMac", targets: ["PandaemonMac"])],
    targets: [
        .executableTarget(name: "PandaemonMac"),
        .testTarget(name: "PandaemonMacTests", dependencies: ["PandaemonMac"]),
    ]
)
