#!/usr/bin/env swift
// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import Foundation

// Renders Quarter Passed's macOS AppIcon.icns from the exact geometry and colors
// of assets/logo.svg in a 512x512 flipped coordinate space.

private func svgAngle(_ ux: CGFloat, _ uy: CGFloat, _ vx: CGFloat, _ vy: CGFloat) -> CGFloat {
    let dot = ux * vx + uy * vy
    let len = sqrt(ux * ux + uy * uy) * sqrt(vx * vx + vy * vy)
    guard len > 0 else { return 0 }
    let cosVal = max(-1.0, min(1.0, dot / len))
    let sign: CGFloat = (ux * vy - uy * vx) < 0 ? -1.0 : 1.0
    return sign * acos(cosVal)
}

/// Appends an SVG elliptical arc command (`A rx ry xAxisRotation largeArcFlag sweepFlag x y`)
/// using W3C SVG 1.1 F.6.5 endpoint-to-center parameterization and cubic Bezier segments.
private func addSVGArc(
    to path: CGMutablePath,
    rx rxIn: CGFloat,
    ry ryIn: CGFloat,
    xAxisRotationDeg: CGFloat,
    largeArcFlag: Bool,
    sweepFlag: Bool,
    x: CGFloat,
    y: CGFloat
) {
    let p1 = path.currentPoint
    let x1 = p1.x
    let y1 = p1.y
    let x2 = x
    let y2 = y

    if abs(x1 - x2) < 1e-6 && abs(y1 - y2) < 1e-6 {
        return
    }
    var rx = abs(rxIn)
    var ry = abs(ryIn)
    if rx < 1e-6 || ry < 1e-6 {
        path.addLine(to: CGPoint(x: x2, y: y2))
        return
    }

    let phi = xAxisRotationDeg * .pi / 180.0
    let cosPhi = cos(phi)
    let sinPhi = sin(phi)

    let dx2 = (x1 - x2) * 0.5
    let dy2 = (y1 - y2) * 0.5
    let x1p = cosPhi * dx2 + sinPhi * dy2
    let y1p = -sinPhi * dx2 + cosPhi * dy2

    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry)
    if lambda > 1.0 {
        let s = sqrt(lambda)
        rx *= s
        ry *= s
    }

    let rx2 = rx * rx
    let ry2 = ry * ry
    let x1p2 = x1p * x1p
    let y1p2 = y1p * y1p

    let denom = rx2 * y1p2 + ry2 * x1p2
    let num = max(0.0, rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2)
    let factor = denom > 0 ? sqrt(num / denom) : 0.0
    let sign: CGFloat = (largeArcFlag == sweepFlag) ? -1.0 : 1.0
    let cxp = sign * factor * (rx * y1p / ry)
    let cyp = sign * factor * (-ry * x1p / rx)

    let cx = cosPhi * cxp - sinPhi * cyp + (x1 + x2) * 0.5
    let cy = sinPhi * cxp + cosPhi * cyp + (y1 + y2) * 0.5

    let ux = (x1p - cxp) / rx
    let uy = (y1p - cyp) / ry
    let vx = (-x1p - cxp) / rx
    let vy = (-y1p - cyp) / ry

    let theta1 = svgAngle(1.0, 0.0, ux, uy)
    var dTheta = svgAngle(ux, uy, vx, vy)
    if !sweepFlag && dTheta > 0 {
        dTheta -= 2.0 * .pi
    } else if sweepFlag && dTheta < 0 {
        dTheta += 2.0 * .pi
    }

    let segments = max(1, Int(ceil(abs(dTheta) / (.pi * 0.25))))
    let delta = dTheta / CGFloat(segments)

    let mapPoint: (CGFloat, CGFloat) -> CGPoint = { px, py in
        let sx = px * rx
        let sy = py * ry
        return CGPoint(
            x: cosPhi * sx - sinPhi * sy + cx,
            y: sinPhi * sx + cosPhi * sy + cy
        )
    }

    for i in 0..<segments {
        let t1 = theta1 + CGFloat(i) * delta
        let t2 = t1 + delta
        let alpha = (4.0 / 3.0) * tan((t2 - t1) * 0.25)

        let cos1 = cos(t1)
        let sin1 = sin(t1)
        let cos2 = cos(t2)
        let sin2 = sin(t2)

        let c1 = mapPoint(cos1 - alpha * sin1, sin1 + alpha * cos1)
        let c2 = mapPoint(cos2 + alpha * sin2, sin2 - alpha * cos2)
        let endPt = (i == segments - 1) ? CGPoint(x: x2, y: y2) : mapPoint(cos2, sin2)
        path.addCurve(to: endPt, control1: c1, control2: c2)
    }
}

private func srgbColor(_ r: Int, _ g: Int, _ b: Int, alpha: CGFloat = 1.0) -> CGColor {
    NSColor(
        srgbRed: CGFloat(r) / 255.0,
        green: CGFloat(g) / 255.0,
        blue: CGFloat(b) / 255.0,
        alpha: alpha
    ).cgColor
}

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

    // Transform into SVG 512x512 flipped (y-down) coordinate space.
    cg.saveGState()
    cg.translateBy(x: 0, y: s)
    let scale = s / 512.0
    cg.scaleBy(x: scale, y: -scale)

    let bgDark = srgbColor(0x12, 0x12, 0x15)
    let teal = srgbColor(0x00, 0xAF, 0x94)
    let orange = srgbColor(0xFE, 0x55, 0x01)
    let white = srgbColor(0xFF, 0xFF, 0xFF)

    // 1. Dark squircle backdrop: <rect x="50" y="50" width="412" height="412" rx="92" fill="#121215" />
    let cardRect = CGRect(x: 50, y: 50, width: 412, height: 412)
    let cardPath = CGPath(roundedRect: cardRect, cornerWidth: 92, cornerHeight: 92, transform: nil)
    cg.addPath(cardPath)
    cg.setFillColor(bgDark)
    cg.fillPath()

    // 2. Teal upper quarter arc (#00AF94)
    let tealPath = CGMutablePath()
    tealPath.move(to: CGPoint(x: 152, y: 140))
    addSVGArc(to: tealPath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 156, y: 136)
    tealPath.addLine(to: CGPoint(x: 168, y: 136))
    addSVGArc(to: tealPath, rx: 208, ry: 208, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 372.42, y: 305.56)
    addSVGArc(to: tealPath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 369.17, y: 310.16)
    tealPath.addLine(to: CGPoint(x: 345.51, y: 314.14))
    addSVGArc(to: tealPath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 340.85, y: 310.87)
    addSVGArc(to: tealPath, rx: 176, ry: 176, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: false, x: 168, y: 168)
    tealPath.addLine(to: CGPoint(x: 156, y: 168))
    addSVGArc(to: tealPath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 152, y: 164)
    tealPath.closeSubpath()
    cg.addPath(tealPath)
    cg.setFillColor(teal)
    cg.fillPath()

    // 3. Orange lower-right cap (#FE5501)
    let orangePath = CGMutablePath()
    orangePath.move(to: CGPoint(x: 347.38, y: 329.02))
    orangePath.addLine(to: CGPoint(x: 371.29, y: 327.02))
    addSVGArc(to: orangePath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 375.57, y: 330.68)
    addSVGArc(to: orangePath, rx: 208, ry: 208, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 376, y: 344)
    orangePath.addLine(to: CGPoint(x: 376, y: 356))
    addSVGArc(to: orangePath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 372, y: 360)
    orangePath.addLine(to: CGPoint(x: 348, y: 360))
    addSVGArc(to: orangePath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 344, y: 356)
    orangePath.addLine(to: CGPoint(x: 344, y: 344))
    addSVGArc(to: orangePath, rx: 176, ry: 176, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: false, x: 343.68, y: 333.34)
    addSVGArc(to: orangePath, rx: 4, ry: 4, xAxisRotationDeg: 0, largeArcFlag: false, sweepFlag: true, x: 347.38, y: 329.02)
    orangePath.closeSubpath()
    cg.addPath(orangePath)
    cg.setFillColor(orange)
    cg.fillPath()

    // 4. White L-shaped hands
    let vHand = CGPath(roundedRect: CGRect(x: 152, y: 184, width: 32, height: 160), cornerWidth: 4, cornerHeight: 4, transform: nil)
    cg.addPath(vHand)
    cg.setFillColor(white)
    cg.fillPath()

    let hHand = CGPath(roundedRect: CGRect(x: 168, y: 328, width: 160, height: 32), cornerWidth: 4, cornerHeight: 4, transform: nil)
    cg.addPath(hHand)
    cg.setFillColor(white)
    cg.fillPath()

    // 5. Outer white pivot circle + inner dark pivot hole
    cg.setFillColor(white)
    cg.fillEllipse(in: CGRect(x: 168 - 32, y: 344 - 32, width: 64, height: 64))

    cg.setFillColor(bgDark)
    cg.fillEllipse(in: CGRect(x: 168 - 16, y: 344 - 16, width: 32, height: 32))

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
