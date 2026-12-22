// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import Foundation
import QpCore
import SwiftUI

@MainActor
final class StatusController: NSObject {
    private let statusItem: NSStatusItem
    private let popover: NSPopover
    private let viewModel: MenuBarViewModel
    private let client: QpClient?
    private let workerQueue = DispatchQueue(label: "com.earv1.QuarterPassed.worker", qos: .userInitiated)
    private var tickTimer: Timer?
    private var sleepObserver: NSObjectProtocol?
    private var wakeObserver: NSObjectProtocol?

    private nonisolated static let subscribePatterns = [
        "entry.*",
        "timer.tick",
        "idle.*",
        "config.reloaded",
        "lua.error",
        "daemon.*",
        "system.*",
    ]

    override init() {
        self.statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        self.popover = NSPopover()
        self.viewModel = MenuBarViewModel()

        let daemonBin = Self.resolveBundledDaemonBinary()
        do {
            self.client = try QpClient(config: QpClient.InitConfig(daemonBin: daemonBin))
        } catch {
            self.client = nil
            self.viewModel.isConnected = false
            self.viewModel.errorMessage = "Failed to initialize qp client: \(error.localizedDescription)"
        }

        super.init()

        configurePopover()
        configureStatusItem()
        wireViewModelActions()
        startTickTimer()
        observeSleepWake()
        bootstrapDaemonAndSubscribe()
    }

    deinit {
        tickTimer?.invalidate()
        if let sleepObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(sleepObserver)
        }
        if let wakeObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(wakeObserver)
        }
    }

    private static func resolveBundledDaemonBinary() -> String {
        if let exeURL = Bundle.main.executableURL {
            let bundled = exeURL.deletingLastPathComponent().appendingPathComponent("qp")
            if FileManager.default.isExecutableFile(atPath: bundled.path) {
                return bundled.path
            }
        }
        return "qp"
    }

    private func configurePopover() {
        popover.behavior = .transient
        popover.animates = true
        popover.contentSize = NSSize(width: 340, height: 460)
        popover.contentViewController = NSHostingController(rootView: PopoverView(model: viewModel))
    }

    private func configureStatusItem() {
        guard let button = statusItem.button else { return }
        button.target = self
        button.action = #selector(togglePopover(_:))
        button.sendAction(on: [.leftMouseUp, .rightMouseUp])
        updateStatusItemAppearance()
    }

    private func wireViewModelActions() {
        viewModel.onStartOrSwitch = { [weak self] project, tags in
            self?.handleStartOrSwitch(project: project, tags: tags)
        }
        viewModel.onStop = { [weak self] in
            self?.handleStop()
        }
        viewModel.onResume = { [weak self] entry in
            self?.handleStartOrSwitch(project: entry.project, tags: entry.tags, note: entry.note)
        }
        viewModel.onSystemStart = { [weak self] systemName, project, tags in
            self?.handleSystemStart(system: systemName, project: project, tags: tags)
        }
        viewModel.onSystemPauseToggle = { [weak self] in
            self?.handleSystemPauseToggle()
        }
        viewModel.onSystemSkip = { [weak self] in
            self?.handleSystemSkip()
        }
        viewModel.onSystemStop = { [weak self] in
            self?.handleSystemStop()
        }
        viewModel.onReloadLua = { [weak self] in
            self?.handleReloadLua()
        }
        viewModel.onOpenConfig = { [weak self] in
            self?.handleOpenConfig()
        }
        viewModel.onToggleLoginItem = { [weak self] in
            self?.handleToggleLoginItem()
        }
        viewModel.onQuit = {
            NSApplication.shared.terminate(nil)
        }
    }

    private func startTickTimer() {
        tickTimer = Timer.scheduledTimer(withTimeInterval: 1.0, repeats: true) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                self.viewModel.now = Date()
                self.updateStatusItemAppearance()
            }
        }
    }

    private func observeSleepWake() {
        let nc = NSWorkspace.shared.notificationCenter
        sleepObserver = nc.addObserver(
            forName: NSWorkspace.willSleepNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor in
                self?.emitSystemEvent("ext.system.sleep")
            }
        }
        wakeObserver = nc.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor in
                self?.emitSystemEvent("ext.system.wake")
                self?.refreshSnapshot()
            }
        }
    }

    private func emitSystemEvent(_ eventType: String) {
        guard let client else { return }
        workerQueue.async {
            _ = try? client.emit(type: eventType, source: "menubar", payload: .object([:]))
        }
    }

    private func bootstrapDaemonAndSubscribe() {
        guard let client else { return }
        workerQueue.async { [weak self] in
            do {
                _ = try client.ensureDaemon()
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isConnected = false
                    self.viewModel.errorMessage = error.localizedDescription
                    self.updateStatusItemAppearance()
                }
            }

            do {
                try client.subscribe(patterns: Self.subscribePatterns) { [weak self] event in
                    Task { @MainActor [weak self] in
                        guard let self else { return }
                        if event.type == "connection.changed" {
                            let connected = event.payload.objectValue?["connected"]?.boolValue ?? false
                            self.viewModel.isConnected = connected
                            if connected {
                                self.viewModel.errorMessage = nil
                                self.refreshSnapshot()
                            } else {
                                self.updateStatusItemAppearance()
                            }
                            return
                        }
                        self.refreshSnapshot()
                    }
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.errorMessage = "Event subscription failed: \(error.localizedDescription)"
                }
            }
        }
    }

    private func refreshSnapshot() {
        guard let client else { return }
        workerQueue.async { [weak self] in
            do {
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    self?.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isConnected = false
                    self.viewModel.errorMessage = error.localizedDescription
                    self.updateStatusItemAppearance()
                }
            }
        }
    }

    private func applySnapshot(_ snap: UiSnapshot) {
        viewModel.snapshot = snap
        viewModel.now = Date()
        viewModel.isConnected = true
        viewModel.errorMessage = nil
        updateStatusItemAppearance()
    }

    private static let menuBarLogoImage: NSImage = makeMenuBarLogoImage()

    private static func makeMenuBarLogoImage() -> NSImage {
        let size = NSSize(width: 18, height: 18)
        let image = NSImage(size: size, flipped: true) { _ in
            guard let cg = NSGraphicsContext.current?.cgContext else { return false }
            cg.setAllowsAntialiasing(true)
            cg.setShouldAntialias(true)

            // Map the 240x240 logo mark bounding box (136..376, 136..376) into 16x16pt centered in 18x18pt.
            let scale: CGFloat = 16.0 / 240.0
            cg.translateBy(x: 1.0, y: 1.0)
            cg.scaleBy(x: scale, y: scale)
            cg.translateBy(x: -136.0, y: -136.0)

            let black = NSColor.black.cgColor
            cg.setFillColor(black)

            // Upper quarter arc
            let arc = CGMutablePath()
            arc.move(to: CGPoint(x: 152, y: 140))
            arc.addQuadCurve(to: CGPoint(x: 156, y: 136), control: CGPoint(x: 152, y: 136))
            arc.addLine(to: CGPoint(x: 168, y: 136))
            arc.addArc(
                center: CGPoint(x: 168, y: 344),
                radius: 208,
                startAngle: -.pi / 2,
                endAngle: atan2(305.56 - 344.0, 372.42 - 168.0),
                clockwise: false
            )
            arc.addLine(to: CGPoint(x: 369.17, y: 310.16))
            arc.addLine(to: CGPoint(x: 345.51, y: 314.14))
            arc.addLine(to: CGPoint(x: 340.85, y: 310.87))
            arc.addArc(
                center: CGPoint(x: 168, y: 344),
                radius: 176,
                startAngle: atan2(310.87 - 344.0, 340.85 - 168.0),
                endAngle: -.pi / 2,
                clockwise: true
            )
            arc.addLine(to: CGPoint(x: 156, y: 168))
            arc.addQuadCurve(to: CGPoint(x: 152, y: 164), control: CGPoint(x: 152, y: 168))
            arc.closeSubpath()
            cg.addPath(arc)
            cg.fillPath()

            // Lower-right cap
            let cap = CGMutablePath()
            cap.move(to: CGPoint(x: 347.38, y: 329.02))
            cap.addLine(to: CGPoint(x: 371.29, y: 327.02))
            cap.addLine(to: CGPoint(x: 375.57, y: 330.68))
            cap.addArc(
                center: CGPoint(x: 168, y: 344),
                radius: 208,
                startAngle: atan2(330.68 - 344.0, 375.57 - 168.0),
                endAngle: 0,
                clockwise: false
            )
            cap.addLine(to: CGPoint(x: 376, y: 356))
            cap.addQuadCurve(to: CGPoint(x: 372, y: 360), control: CGPoint(x: 376, y: 360))
            cap.addLine(to: CGPoint(x: 348, y: 360))
            cap.addQuadCurve(to: CGPoint(x: 344, y: 356), control: CGPoint(x: 344, y: 360))
            cap.addLine(to: CGPoint(x: 344, y: 344))
            cap.addArc(
                center: CGPoint(x: 168, y: 344),
                radius: 176,
                startAngle: 0,
                endAngle: atan2(333.34 - 344.0, 343.68 - 168.0),
                clockwise: true
            )
            cap.closeSubpath()
            cg.addPath(cap)
            cg.fillPath()

            // L-shaped hands
            cg.addPath(CGPath(roundedRect: CGRect(x: 152, y: 184, width: 32, height: 160), cornerWidth: 4, cornerHeight: 4, transform: nil))
            cg.fillPath()
            cg.addPath(CGPath(roundedRect: CGRect(x: 168, y: 328, width: 160, height: 32), cornerWidth: 4, cornerHeight: 4, transform: nil))
            cg.fillPath()

            // Pivot ring (outer filled, inner punched out with .clear for crisp template rendering)
            cg.fillEllipse(in: CGRect(x: 168 - 32, y: 344 - 32, width: 64, height: 64))
            cg.saveGState()
            cg.setBlendMode(.clear)
            cg.fillEllipse(in: CGRect(x: 168 - 16, y: 344 - 16, width: 32, height: 32))
            cg.restoreGState()

            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = "Quarter Passed"
        return image
    }

    private func updateStatusItemAppearance() {
        guard let button = statusItem.button else { return }
        let running = viewModel.runningEntry
        let activeSystem = viewModel.activeSystem
        button.image = Self.menuBarLogoImage
        button.imagePosition = (running != nil || activeSystem != nil) ? .imageLeading : .imageOnly
        let title = QpFormatters.formatStatusBarTitle(
            entry: running,
            activeSystem: activeSystem,
            now: viewModel.now
        )
        button.title = title.isEmpty ? "" : " \(title)"
        button.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .regular)
    }

    private func handleStartOrSwitch(project: String, tags: [String], note: String? = nil) {
        guard let client else { return }
        let isRunning = viewModel.runningEntry != nil
        viewModel.isBusy = true
        workerQueue.async { [weak self] in
            do {
                if isRunning {
                    _ = try client.switchEntry(project: project, tags: tags, note: note)
                } else {
                    _ = try client.start(project: project, tags: tags, note: note, autoStop: true)
                }
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.viewModel.errorMessage = error.localizedDescription
                }
            }
        }
    }

    private func handleStop() {
        guard let client else { return }
        viewModel.isBusy = true
        workerQueue.async { [weak self] in
            do {
                _ = try client.stop(note: nil, reason: nil)
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.viewModel.errorMessage = error.localizedDescription
                }
            }
        }
    }
    private func handleSystemStart(system: String, project: String?, tags: [String]) {
        guard let client else { return }
        viewModel.isBusy = true
        workerQueue.async { [weak self] in
            do {
                _ = try client.systemStart(system: system, project: project, tags: tags)
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.viewModel.errorMessage = error.localizedDescription
                }
            }
        }
    }

    private func handleSystemPauseToggle() {
        guard let client else { return }
        let isPaused = viewModel.activeSystem?.paused ?? false
        viewModel.isBusy = true
        workerQueue.async { [weak self] in
            do {
                if isPaused {
                    _ = try client.systemResume()
                } else {
                    _ = try client.systemPause()
                }
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.viewModel.errorMessage = error.localizedDescription
                }
            }
        }
    }

    private func handleSystemSkip() {
        guard let client else { return }
        viewModel.isBusy = true
        workerQueue.async { [weak self] in
            do {
                _ = try client.systemSkip()
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.viewModel.errorMessage = error.localizedDescription
                }
            }
        }
    }

    private func handleSystemStop() {
        guard let client else { return }
        viewModel.isBusy = true
        workerQueue.async { [weak self] in
            do {
                _ = try client.systemStop()
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.viewModel.errorMessage = error.localizedDescription
                }
            }
        }
    }


    private func handleReloadLua() {
        guard let client else { return }
        viewModel.isBusy = true
        workerQueue.async { [weak self] in
            do {
                _ = try client.reload()
                let snap = try client.snapshot()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.applySnapshot(snap)
                }
            } catch {
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.viewModel.isBusy = false
                    self.viewModel.errorMessage = error.localizedDescription
                }
            }
        }
    }

    private func handleOpenConfig() {
        do {
            let paths = try QpClient.defaultPaths()
            let configDirURL = URL(fileURLWithPath: paths.configDir, isDirectory: true)
            let configFileURL = URL(fileURLWithPath: paths.configFile)
            let fm = FileManager.default
            if !fm.fileExists(atPath: configFileURL.path) {
                try fm.createDirectory(at: configDirURL, withIntermediateDirectories: true)
                let starter = """
                -- Quarter Passed configuration (~/.config/quarter-passed/init.lua)
                local systems = require("qp.systems")
                qp.setup({
                    tick_interval = "15m",
                    idle_timeout = "5m",
                })
                qp.system.use("30-30")
                """
                try starter.write(to: configFileURL, atomically: true, encoding: .utf8)
            }
            NSWorkspace.shared.open(configFileURL)
        } catch {
            viewModel.errorMessage = "Could not open init.lua: \(error.localizedDescription)"
        }
    }

    private func handleToggleLoginItem() {
        if let err = LoginItem.toggle() {
            viewModel.errorMessage = err
        }
        viewModel.launchAtLogin = LoginItem.isEnabled
    }

    @objc private func togglePopover(_ sender: AnyObject?) {
        guard let button = statusItem.button else { return }
        if popover.isShown {
            popover.performClose(sender)
        } else {
            viewModel.launchAtLogin = LoginItem.isEnabled
            viewModel.now = Date()
            popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
            NSApplication.shared.activate(ignoringOtherApps: true)
            refreshSnapshot()
        }
    }
}
