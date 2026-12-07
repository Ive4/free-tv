// swift-tools-version:5.5
import PackageDescription

let package = Package(
    name: "free-tv",
    platforms: [.iOS(.v15)],
    products: [.library(name: "free-tv", type: .static, targets: ["HGhubRemote"])],
    dependencies: [.package(name: "Tauri", path: "../.tauri/tauri-api")],
    targets: [
        .target(name: "HGhubRemote", dependencies: ["Tauri", "RemoteAsr"]),
        .target(name: "RemoteAsr", cSettings: [.headerSearchPath("vendor")])
    ]
)
