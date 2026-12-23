// swift-tools-version: 5.10
import PackageDescription

let package = Package(
    name: "Noise",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "Noise", targets: ["Noise"])],
    targets: [
        .executableTarget(name: "Noise"),
        .testTarget(name: "NoiseTests", dependencies: ["Noise"])
    ]
)
