// swift-tools-version:6.0
import PackageDescription

let package = Package(
  name: "MetalXMR",
  platforms: [.macOS(.v14)],
  targets: [
    // En-tête C de la bibliothèque Rust (target/release/libmetalxmr_native.a).
    .target(name: "CMetalXMR"),
    .executableTarget(
      name: "MetalXMR",
      dependencies: ["CMetalXMR"],
      swiftSettings: [.swiftLanguageMode(.v5)],
      linkerSettings: [
        .unsafeFlags(["-L", "../target/release"]),
        .linkedLibrary("metalxmr_native"),
        .linkedLibrary("c++"),
        .linkedLibrary("sqlite3"),
        .linkedLibrary("iconv"),
        .linkedLibrary("resolv"),
        .linkedFramework("Security"),
        .linkedFramework("CoreFoundation"),
        .linkedFramework("SystemConfiguration"),
        .linkedFramework("IOKit"),
      ]
    ),
  ]
)
