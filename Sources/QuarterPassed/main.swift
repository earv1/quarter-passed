// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import Darwin
import Foundation
import QpCore
import SwiftUI

private let appVersion = "0.1.0"

private func writeStderr(_ message: String) {
    if let data = (message + "\n").data(using: .utf8) {
        FileHandle.standardError.write(data)
    }
}

@MainActor
private struct PreviewCanvasView: View {
    let model: MenuBarViewModel
    let isDark: Bool

    var body: some View {
        let backdrop = isDark
            ? Color(red: 0.09, green: 0.09, blue: 0.105)
            : Color(red: 0.87, green: 0.88, blue: 0.90)
        let cardBg = isDark
            ? Color(white: 0.16)
            : Color(white: 0.97)

        ZStack {
            backdrop
            PopoverView(model: model)
                .background(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .fill(cardBg)
                        .shadow(color: Color.black.opacity(isDark ? 0.5 : 0.18), radius: 12, y: 4)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .stroke(Color.primary.opacity(isDark ? 0.16 : 0.12), lineWidth: 1)
                )
                .padding(16)
        }
        .environment(\.colorScheme, isDark ? .dark : .light)
    }
}

@MainActor
private func renderPreview(to dirPath: String) throws {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)

    let dirURL = URL(fileURLWithPath: dirPath, isDirectory: true)
    try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)

    let configs: [(filename: String, appearanceName: NSAppearance.Name, isDark: Bool)] = [
        ("preview-dark.png", .darkAqua, true),
        ("preview-light.png", .aqua, false),
    ]

    for cfg in configs {
        guard let appearance = NSAppearance(named: cfg.appearanceName) else { continue }
        let model = try MenuBarViewModel.forDemoPreview()
        let rootView = PreviewCanvasView(model: model, isDark: cfg.isDark)
        let hostingView = NSHostingView(rootView: rootView)
        hostingView.appearance = appearance

        let fitting = hostingView.fittingSize
        let width = max(372, ceil(fitting.width))
        let height = max(460, ceil(fitting.height))
        hostingView.frame = NSRect(x: 0, y: 0, width: width, height: height)

        let window = NSWindow(
            contentRect: hostingView.frame,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        window.appearance = appearance
        window.isOpaque = false
        window.backgroundColor = .clear
        window.contentView = hostingView
        hostingView.layoutSubtreeIfNeeded()

        let scale = 2
        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: Int(width) * scale,
            pixelsHigh: Int(height) * scale,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else { continue }
        rep.size = NSSize(width: width, height: height)

        NSGraphicsContext.saveGraphicsState()
        appearance.performAsCurrentDrawingAppearance {
            if let ctx = NSGraphicsContext(bitmapImageRep: rep) {
                NSGraphicsContext.current = ctx
                hostingView.displayIgnoringOpacity(hostingView.bounds, in: ctx)
                ctx.flushGraphics()
            }
        }
        NSGraphicsContext.restoreGraphicsState()

        if let png = rep.representation(using: .png, properties: [:]) {
            let outURL = dirURL.appendingPathComponent(cfg.filename)
            try png.write(to: outURL)
            print(outURL.path)
        }
    }
}

let arguments = CommandLine.arguments

if arguments.contains("--version") {
    print("QuarterPassed \(appVersion)")
    exit(0)
}

if let idx = arguments.firstIndex(of: "--render-preview") {
    let dir = (idx + 1 < arguments.count) ? arguments[idx + 1] : "/tmp/qp-preview"
    MainActor.assumeIsolated {
        do {
            try renderPreview(to: dir)
            exit(0)
        } catch {
            writeStderr("render-preview failed: \(error)")
            exit(1)
        }
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let delegate = AppDelegate()
    app.delegate = delegate
    app.setActivationPolicy(.accessory)
    app.run()
}
