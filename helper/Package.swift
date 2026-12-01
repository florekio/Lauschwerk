// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "lauschwerk-capture",
    platforms: [.macOS("15.0")],
    targets: [
        .executableTarget(
            name: "lauschwerk-capture",
            path: "Sources/lauschwerk-capture"
        )
    ]
)
