// swift-tools-version: 5.9
// SPDX-License-Identifier: GPL-3.0-only
import PackageDescription

let package = Package(
    name: "QuarterPassed",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "QpCore", targets: ["QpCore"]),
        .executable(name: "QuarterPassed", targets: ["QuarterPassed"]),
    ],
    targets: [
        .target(
            name: "QpCore",
            dependencies: ["CQpFFI"],
            path: "Sources/QpCore",
            linkerSettings: [
                .linkedFramework("CoreFoundation"),
                .linkedFramework("IOKit"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        .executableTarget(
            name: "QuarterPassed",
            dependencies: ["QpCore"],
            path: "Sources/QuarterPassed",
            exclude: ["Resources", "Entitlements"]
        ),
        .testTarget(
            name: "QpCoreTests",
            dependencies: ["QpCore"],
            path: "Tests/QpCoreTests"
        ),
        .binaryTarget(
            name: "CQpFFI",
            path: "build/QpFFI.xcframework"
        ),
    ]
)
