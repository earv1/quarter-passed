#!/usr/bin/env swift
// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import Foundation

// Renders Quarter Passed's macOS AppIcon.icns: a crisp geometric dark slate clock dial
// with a highlighted top-right quarter wedge representing "quarter passed", framed in a
// standard macOS squircle.

func renderIcon(size px: Int) -> NSBitmapImageRep {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: px,
        pixelsHigh: px,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .calibratedRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    )!
    let s = CGFloat(px)
    rep.size = NSSize(width: s, height: s)

    NSGraphicsContext.saveGraphicsState()
    let ctx = NSGraphicsContext(bitmapImageRep: rep)!
    NSGraphicsContext.current = ctx
    let cg = ctx.cgContext
    cg.setAllowsAntialiasing(true)
    cg.setShouldAntialias(true)
    cg.interpolationQuality = .high

    cg.clear(CGRect(x: 0, y: 0, width: s, height: s))

    let inset = s * 0.095
    let cardRect = CGRect(x: inset, y: inset, width: s - inset * 2, height: s - inset * 2)
    let cornerRadius = cardRect.width * 0.226
    let cardPath = CGPath(roundedRect: cardRect, cornerWidth: cornerRadius, cornerHeight: cornerRadius, transform: nil)

    let colorSpace = CGColorSpaceCreateDeviceRGB()

    // Outer drop shadow
    cg.saveGState()
    cg.setShadow(
        offset: CGSize(width: 0, height: -s * 0.015),
        blur: s * 0.032,
        color: NSColor.black.withAlphaComponent(0.38).cgColor
    )
    cg.addPath(cardPath)
    cg.setFillColor(NSColor(srgbRed: 0.09, green: 0.11, blue: 0.14, alpha: 1.0).cgColor)
    cg.fillPath()
    cg.restoreGState()

    // Clip to squircle
    cg.saveGState()
    cg.addPath(cardPath)
    cg.clip()

    // Dark slate vertical gradient backdrop
    let bgColors = [
        NSColor(srgbRed: 0.14, green: 0.17, blue: 0.22, alpha: 1.0).cgColor,
        NSColor(srgbRed: 0.07, green: 0.09, blue: 0.12, alpha: 1.0).cgColor,
    ] as CFArray
    if let bgGrad = CGGradient(colorsSpace: colorSpace, colors: bgColors, locations: [0.0, 1.0]) {
        cg.drawLinearGradient(
            bgGrad,
            start: CGPoint(x: cardRect.midX, y: cardRect.maxY),
            end: CGPoint(x: cardRect.midX, y: cardRect.minY),
            options: []
        )
    }

    // Subtle inner rim highlight
    cg.addPath(cardPath)
    cg.setStrokeColor(NSColor.white.withAlphaComponent(0.10).cgColor)
    cg.setLineWidth(max(1.0, s * 0.008))
    cg.strokePath()

    // Circular clock dial
    let center = CGPoint(x: s * 0.5, y: s * 0.5)
    let dialRadius = cardRect.width * 0.375
    let dialRect = CGRect(
        x: center.x - dialRadius,
        y: center.y - dialRadius,
        width: dialRadius * 2,
        height: dialRadius * 2
    )

    // Dial interior fill
    cg.setFillColor(NSColor(srgbRed: 0.11, green: 0.14, blue: 0.18, alpha: 1.0).cgColor)
    cg.fillEllipse(in: dialRect)

    // Highlighted top-right quarter wedge (12 o'clock to 3 o'clock)
    // In CoreGraphics y-up coordinates: 12 o'clock = pi/2, 3 o'clock = 0.
    let wedgeRadius = dialRadius * 0.90
    let wedgePath = CGMutablePath()
    wedgePath.move(to: center)
    wedgePath.addArc(
        center: center,
        radius: wedgeRadius,
        startAngle: .pi / 2,
        endAngle: 0,
        clockwise: true
    )
    wedgePath.closeSubpath()

    cg.saveGState()
    cg.addPath(wedgePath)
    cg.clip()
    let wedgeColors = [
        NSColor(srgbRed: 0.20, green: 0.85, blue: 0.65, alpha: 1.0).cgColor,
        NSColor(srgbRed: 0.08, green: 0.68, blue: 0.55, alpha: 1.0).cgColor,
    ] as CFArray
    if let wedgeGrad = CGGradient(colorsSpace: colorSpace, colors: wedgeColors, locations: [0.0, 1.0]) {
        cg.drawLinearGradient(
            wedgeGrad,
            start: CGPoint(x: center.x, y: center.y + wedgeRadius),
            end: CGPoint(x: center.x + wedgeRadius, y: center.y),
            options: []
        )
    }
    cg.restoreGState()

    // Dial outer ring
    cg.setStrokeColor(NSColor(srgbRed: 0.36, green: 0.43, blue: 0.52, alpha: 0.65).cgColor)
    cg.setLineWidth(max(1.0, s * 0.018))
    cg.strokeEllipse(in: dialRect)

    // 12 hour tick marks
    for i in 0..<12 {
        let angle = CGFloat(i) * (.pi / 6.0)
        let isCardinal = (i % 3 == 0)
        let outerR = dialRadius * 0.88
        let innerR = dialRadius * (isCardinal ? 0.72 : 0.78)
        let p1 = CGPoint(x: center.x + cos(angle) * innerR, y: center.y + sin(angle) * innerR)
        let p2 = CGPoint(x: center.x + cos(angle) * outerR, y: center.y + sin(angle) * outerR)

        cg.setLineCap(.round)
        cg.setLineWidth(max(0.8, s * (isCardinal ? 0.016 : 0.009)))
        let inWedge = (i >= 0 && i <= 3)
        let tickColor = inWedge
            ? NSColor(srgbRed: 0.06, green: 0.14, blue: 0.13, alpha: 0.75).cgColor
            : NSColor(srgbRed: 0.75, green: 0.82, blue: 0.90, alpha: isCardinal ? 0.75 : 0.40).cgColor
        cg.setStrokeColor(tickColor)
        cg.move(to: p1)
        cg.addLine(to: p2)
        cg.strokePath()
    }

    // Crisp clock hands bounding the quarter (12 o'clock and 3 o'clock)
    cg.setLineCap(.round)
    cg.setStrokeColor(NSColor.white.withAlphaComponent(0.95).cgColor)
    cg.setLineWidth(max(1.0, s * 0.022))

    // Minute hand (12 o'clock)
    cg.move(to: center)
    cg.addLine(to: CGPoint(x: center.x, y: center.y + dialRadius * 0.66))
    cg.strokePath()

    // Quarter hand (3 o'clock)
    cg.move(to: center)
    cg.addLine(to: CGPoint(x: center.x + dialRadius * 0.56, y: center.y))
    cg.strokePath()

    // Center pivot cap
    let pivotR = max(1.2, s * 0.032)
    let pivotRect = CGRect(x: center.x - pivotR, y: center.y - pivotR, width: pivotR * 2, height: pivotR * 2)
    cg.setFillColor(NSColor.white.cgColor)
    cg.fillEllipse(in: pivotRect)

    let innerPivotR = pivotR * 0.45
    let innerPivotRect = CGRect(
        x: center.x - innerPivotR,
        y: center.y - innerPivotR,
        width: innerPivotR * 2,
        height: innerPivotR * 2
    )
    cg.setFillColor(NSColor(srgbRed: 0.09, green: 0.12, blue: 0.16, alpha: 1.0).cgColor)
    cg.fillEllipse(in: innerPivotRect)

    cg.restoreGState()
    NSGraphicsContext.restoreGraphicsState()
    return rep
}

let args = CommandLine.arguments
let outDir = args.count > 1 ? args[1] : "Sources/QuarterPassed/Resources"
let fm = FileManager.default
let outURL = URL(fileURLWithPath: outDir, isDirectory: true)
try fm.createDirectory(at: outURL, withIntermediateDirectories: true)

let iconsetURL = outURL.appendingPathComponent("AppIcon.iconset", isDirectory: true)
try? fm.removeItem(at: iconsetURL)
try fm.createDirectory(at: iconsetURL, withIntermediateDirectories: true)

let specs: [(String, Int)] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
]

for (name, px) in specs {
    let rep = renderIcon(size: px)
    let data = rep.representation(using: .png, properties: [:])!
    try data.write(to: iconsetURL.appendingPathComponent(name))
}

let icnsURL = outURL.appendingPathComponent("AppIcon.icns")
let proc = Process()
proc.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
proc.arguments = ["-c", "icns", "-o", icnsURL.path, iconsetURL.path]
try proc.run()
proc.waitUntilExit()
guard proc.terminationStatus == 0 else {
    fputs("iconutil failed with status \(proc.terminationStatus)\n", stderr)
    exit(1)
}
try? fm.removeItem(at: iconsetURL)
print("Generated \(icnsURL.path)")
