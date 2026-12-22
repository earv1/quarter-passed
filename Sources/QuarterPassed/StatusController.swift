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

    private func updateStatusItemAppearance() {
        guard let button = statusItem.button else { return }
        let running = viewModel.runningEntry
        let symbolName = running != nil ? "clock.badge.checkmark" : "clock"
        if let img = NSImage(systemSymbolName: symbolName, accessibilityDescription: "Quarter Passed") {
            img.isTemplate = true
            button.image = img
        }
        button.imagePosition = running != nil ? .imageLeading : .imageOnly
        let title = QpFormatters.formatStatusBarTitle(entry: running, now: viewModel.now)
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
                qp.config({
                    tick_interval_secs = 900,
                    idle_threshold_secs = 600,
                })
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
