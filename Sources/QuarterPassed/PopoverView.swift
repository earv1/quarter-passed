// SPDX-License-Identifier: GPL-3.0-only
import AppKit
import Observation
import QpCore
import SwiftUI

@MainActor
@Observable
final class MenuBarViewModel {
    var snapshot: UiSnapshot?
    var now: Date = Date()
    var isConnected: Bool = true
    var errorMessage: String?
    var quickInput: String = ""
    var isBusy: Bool = false
    var launchAtLogin: Bool = LoginItem.isEnabled

    var onStartOrSwitch: ((String, [String]) -> Void)?
    var onStop: (() -> Void)?
    var onResume: ((TimeEntry) -> Void)?
    var onSystemStart: ((String, String?, [String]) -> Void)?
    var onSystemPauseToggle: (() -> Void)?
    var onSystemSkip: (() -> Void)?
    var onSystemStop: (() -> Void)?
    var onReloadLua: (() -> Void)?
    var onOpenConfig: (() -> Void)?
    var onToggleLoginItem: (() -> Void)?
    var onQuit: (() -> Void)?

    var runningEntry: TimeEntry? {
        snapshot?.status.running
    }
    var activeSystem: ActiveSystemState? {
        snapshot?.activeSystem ?? snapshot?.status.activeSystem
    }

    var availableSystems: [SystemSummary] {
        guard let systems = snapshot?.availableSystems else { return [] }
        return systems.sorted { lhs, rhs in
            if lhs.isDefault != rhs.isDefault { return lhs.isDefault }
            return lhs.name < rhs.name
        }
    }

    var liveSystemRemainingSecs: Int? {
        activeSystem?.remainingSecs(now: now)
    }

    var liveSystemElapsedSecs: Int {
        activeSystem?.elapsedSecs(now: now) ?? 0
    }


    var liveElapsedSecs: Int {
        guard let running = runningEntry else { return 0 }
        return running.durationSecs(now: now)
    }

    var liveTodayTotalSecs: Int {
        guard let snapshot else { return 0 }
        let base = snapshot.status.todayTotalSecs
        guard let running = snapshot.status.running,
              let snapshotElapsed = snapshot.status.elapsedSecs else {
            return base
        }
        let delta = max(0, running.durationSecs(now: now) - snapshotElapsed)
        return base + delta
    }

    var warningText: String? {
        if !isConnected {
            return errorMessage ?? "Disconnected from qp daemon. Reconnecting…"
        }
        if let err = errorMessage, !err.isEmpty {
            return err
        }
        if let luaErr = snapshot?.lua.lastError, !luaErr.isEmpty {
            return "Lua config error: \(luaErr)"
        }
        return nil
    }

    var isWarningError: Bool {
        !isConnected || errorMessage != nil
    }

    func submitQuickInput() {
        let parsed = QpFormatters.parseQuickInput(quickInput)
        guard !parsed.project.isEmpty else { return }
        onStartOrSwitch?(parsed.project, parsed.tags)
        quickInput = ""
    }

    func selectRecentProject(_ project: String) {
        onStartOrSwitch?(project, [])
    }
    func startSystem(_ name: String) {
        let parsed = QpFormatters.parseQuickInput(quickInput)
        let project: String? = !parsed.project.isEmpty ? parsed.project : runningEntry?.project
        let tags = !parsed.project.isEmpty ? parsed.tags : []
        onSystemStart?(name, project, tags)
        if !parsed.project.isEmpty {
            quickInput = ""
        }
    }


    static func forDemoPreview() throws -> MenuBarViewModel {
        let snap = try QpClient.demoPreviewSnapshot()
        let vm = MenuBarViewModel()
        vm.snapshot = snap
        vm.isConnected = true
        if let running = snap.status.running {
            let elapsed = snap.status.elapsedSecs ?? 1800
            vm.now = running.startedAt.addingTimeInterval(TimeInterval(elapsed))
        }
        return vm
    }
}

struct PopoverView: View {
    @Bindable var model: MenuBarViewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let warning = model.warningText {
                warningBanner(text: warning, isError: model.isWarningError)
            }

            activeTimerCard
            timeSystemSection


            quickStartBar

            Divider()

            todayEntriesSection

            Divider()

            footerSection
        }
        .padding(12)
        .frame(width: 340)
    }

    private func warningBanner(text: String, isError: Bool) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: isError ? "exclamationmark.triangle.fill" : "exclamationmark.circle.fill")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(isError ? Color.red : Color.orange)
                .padding(.top, 1)
            Text(text)
                .font(.system(size: 11))
                .foregroundStyle(.primary)
                .lineLimit(3)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
        }
        .padding(8)
        .background(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .fill((isError ? Color.red : Color.orange).opacity(0.12))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .stroke((isError ? Color.red : Color.orange).opacity(0.30), lineWidth: 1)
        )
    }

    @ViewBuilder
    private var activeTimerCard: some View {
        if let entry = model.runningEntry {
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .center, spacing: 8) {
                    Circle()
                        .fill(Color.green)
                        .frame(width: 8, height: 8)
                        .shadow(color: Color.green.opacity(0.6), radius: 3)

                    Text(entry.project)
                        .font(.system(size: 14, weight: .semibold))
                        .lineLimit(1)
                        .truncationMode(.tail)

                    Spacer(minLength: 6)

                    Text(QpFormatters.formatHMS(model.liveElapsedSecs))
                        .font(.system(size: 15, weight: .semibold, design: .monospaced))
                        .monospacedDigit()
                        .foregroundStyle(.primary)
                }

                if !entry.tags.isEmpty {
                    HStack(spacing: 4) {
                        ForEach(entry.tags, id: \.self) { tag in
                            Text("#\(tag)")
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(
                                    Capsule()
                                        .fill(Color.primary.opacity(0.07))
                                )
                        }
                        Spacer(minLength: 0)
                    }
                }

                HStack(alignment: .center, spacing: 8) {
                    if let note = entry.note, !note.isEmpty {
                        Text(note)
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    } else {
                        Text("Tracking since \(QpFormatters.formatTimeSpan(start: entry.startedAt, end: nil))")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }

                    Spacer(minLength: 6)

                    Button {
                        model.onStop?()
                    } label: {
                        Label("Stop", systemImage: "stop.fill")
                            .font(.system(size: 11, weight: .semibold))
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(.red)
                    .controlSize(.small)
                    .disabled(model.isBusy)
                }
            }
            .padding(10)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color.green.opacity(0.08))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .stroke(Color.green.opacity(0.24), lineWidth: 1)
            )
        } else {
            HStack(spacing: 8) {
                Image(systemName: "clock")
                    .font(.system(size: 14))
                    .foregroundStyle(.secondary)
                VStack(alignment: .leading, spacing: 2) {
                    Text("Not tracking")
                        .font(.system(size: 13, weight: .medium))
                    Text("Enter a project below or click a recent chip to start.")
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
            }
            .padding(10)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color.primary.opacity(0.04))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .stroke(Color.primary.opacity(0.08), lineWidth: 1)
            )
        }
    }
    @ViewBuilder
    private var timeSystemSection: some View {
        if let sys = model.activeSystem {
            let isBreak = sys.kind == .break
            let accent: Color = sys.paused ? .purple : (isBreak ? .orange : .teal)
            let phaseLabel = isBreak ? "Break" : "Work"
            VStack(alignment: .leading, spacing: 7) {
                HStack(alignment: .center, spacing: 6) {
                    Image(systemName: sys.paused ? "pause.circle.fill" : (isBreak ? "cup.and.saucer.fill" : "timer"))
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(accent)

                    Text(sys.system)
                        .font(.system(size: 12, weight: .semibold))
                        .lineLimit(1)

                    Text("\(phaseLabel) · Round \(sys.round)")
                        .font(.system(size: 10, weight: .medium))
                        .foregroundStyle(accent)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Capsule().fill(accent.opacity(0.15)))

                    Spacer(minLength: 4)

                    if sys.paused {
                        Text("Paused")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.purple)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Capsule().fill(Color.purple.opacity(0.14)))
                    } else if sys.awaitingAdvance {
                        Text("Ready")
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(.orange)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Capsule().fill(Color.orange.opacity(0.16)))
                    }
                }

                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    if let rem = model.liveSystemRemainingSecs {
                        Text(QpFormatters.formatCountdown(rem))
                            .font(.system(size: 20, weight: .semibold, design: .monospaced))
                            .monospacedDigit()
                    } else {
                        Text(QpFormatters.formatHMS(model.liveSystemElapsedSecs))
                            .font(.system(size: 20, weight: .semibold, design: .monospaced))
                            .monospacedDigit()
                    }

                    if let next = sys.nextPhase, !next.isEmpty {
                        Text("Next: \(next)")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    } else if model.liveSystemRemainingSecs == nil {
                        Text("Open-ended")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }

                    Spacer(minLength: 0)
                }

                HStack(spacing: 6) {
                    Button {
                        model.onSystemPauseToggle?()
                    } label: {
                        Label(sys.paused ? "Resume" : "Pause", systemImage: sys.paused ? "play.fill" : "pause.fill")
                            .font(.system(size: 10, weight: .medium))
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(model.isBusy)

                    Button {
                        model.onSystemSkip?()
                    } label: {
                        Label(sys.awaitingAdvance ? "Next" : "Skip", systemImage: "forward.end.fill")
                            .font(.system(size: 10, weight: .medium))
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(model.isBusy)

                    Spacer(minLength: 0)

                    Button {
                        model.onSystemStop?()
                    } label: {
                        Label("Stop", systemImage: "xmark")
                            .font(.system(size: 10, weight: .medium))
                    }
                    .buttonStyle(.bordered)
                    .tint(.red)
                    .controlSize(.small)
                    .disabled(model.isBusy)
                }
            }
            .padding(10)
            .background(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(accent.opacity(0.08))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .stroke(accent.opacity(0.24), lineWidth: 1)
            )
        } else if !model.availableSystems.isEmpty {
            VStack(alignment: .leading, spacing: 5) {
                Text("Time System")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .textCase(.uppercase)

                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 5) {
                        ForEach(model.availableSystems) { sys in
                            Button {
                                model.startSystem(sys.name)
                            } label: {
                                HStack(spacing: 3) {
                                    if sys.isDefault {
                                        Image(systemName: "star.fill")
                                            .font(.system(size: 8))
                                            .foregroundStyle(.orange)
                                    }
                                    Text(sys.name)
                                        .font(.system(size: 11, weight: sys.isDefault ? .semibold : .regular))
                                        .lineLimit(1)
                                }
                                .padding(.horizontal, 8)
                                .padding(.vertical, 4)
                                .background(
                                    Capsule()
                                        .fill(sys.isDefault ? Color.accentColor.opacity(0.16) : Color.primary.opacity(0.07))
                                )
                            }
                            .buttonStyle(.plain)
                            .help(sys.description ?? sys.name)
                            .disabled(model.isBusy)
                        }
                    }
                }
            }
        }
    }


    private var quickStartBar: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                TextField("project #tag", text: $model.quickInput)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(size: 12))
                    .onSubmit {
                        model.submitQuickInput()
                    }

                Button(model.runningEntry == nil ? "Start" : "Switch") {
                    model.submitQuickInput()
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
                .disabled(model.isBusy || model.quickInput.trimmingCharacters(in: .whitespaces).isEmpty)
            }

            if let recent = model.snapshot?.recentProjects, !recent.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 5) {
                        ForEach(recent.prefix(6), id: \.self) { project in
                            let isCurrent = model.runningEntry?.project == project
                            Button {
                                model.selectRecentProject(project)
                            } label: {
                                Text(project)
                                    .font(.system(size: 11, weight: isCurrent ? .semibold : .regular))
                                    .lineLimit(1)
                                    .padding(.horizontal, 7)
                                    .padding(.vertical, 3)
                                    .background(
                                        Capsule()
                                            .fill(isCurrent ? Color.accentColor.opacity(0.18) : Color.primary.opacity(0.07))
                                    )
                            }
                            .buttonStyle(.plain)
                            .disabled(model.isBusy || isCurrent)
                        }
                    }
                }
            }
        }
    }

    private var todayEntriesSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Today")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .textCase(.uppercase)

                Spacer()

                Text(QpFormatters.formatCompact(model.liveTodayTotalSecs))
                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                    .monospacedDigit()
                    .foregroundStyle(.primary)
            }

            let entries = model.snapshot?.todayEntries ?? []
            if entries.isEmpty {
                Text("No entries recorded today.")
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .center)
                    .padding(.vertical, 12)
            } else {
                ScrollView {
                    LazyVStack(spacing: 4) {
                        ForEach(entries) { entry in
                            entryRow(entry)
                        }
                    }
                }
                .frame(maxHeight: 220)
            }
        }
    }

    private func entryRow(_ entry: TimeEntry) -> some View {
        HStack(alignment: .center, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 5) {
                    if entry.isRunning {
                        Circle()
                            .fill(Color.green)
                            .frame(width: 6, height: 6)
                    }
                    Text(entry.project)
                        .font(.system(size: 12, weight: .medium))
                        .lineLimit(1)
                        .truncationMode(.tail)
                }

                HStack(spacing: 6) {
                    Text(QpFormatters.formatTimeSpan(start: entry.startedAt, end: entry.endedAt))
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.secondary)

                    if let note = entry.note, !note.isEmpty {
                        Text(note)
                            .font(.system(size: 10))
                            .foregroundStyle(.tertiary)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                }
            }

            Spacer(minLength: 4)

            Text(QpFormatters.formatCompact(entry.durationSecs(now: model.now)))
                .font(.system(size: 11, weight: .medium, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(.secondary)

            if !entry.isRunning {
                Button {
                    model.onResume?(entry)
                } label: {
                    Image(systemName: "play.fill")
                        .font(.system(size: 10))
                        .foregroundStyle(.secondary)
                        .frame(width: 20, height: 20)
                        .background(
                            Circle()
                                .fill(Color.primary.opacity(0.06))
                        )
                }
                .buttonStyle(.plain)
                .help("Resume \(entry.project)")
                .disabled(model.isBusy)
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 5)
        .background(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(entry.isRunning ? Color.green.opacity(0.06) : Color.primary.opacity(0.03))
        )
    }

    private var footerSection: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 10) {
                Button {
                    model.onReloadLua?()
                } label: {
                    Label("Reload init.lua", systemImage: "arrow.clockwise")
                        .font(.system(size: 11))
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .disabled(model.isBusy)

                Button {
                    model.onOpenConfig?()
                } label: {
                    Label("Open init.lua", systemImage: "doc.text")
                        .font(.system(size: 11))
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)

                Spacer()
            }

            HStack {
                Toggle("Launch at Login", isOn: Binding(
                    get: { model.launchAtLogin },
                    set: { _ in model.onToggleLoginItem?() }
                ))
                .toggleStyle(.checkbox)
                .font(.system(size: 11))
                .foregroundStyle(.secondary)

                Spacer()

                Button {
                    model.onQuit?()
                } label: {
                    Text("Quit  ⌘Q")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
                .keyboardShortcut("q", modifiers: .command)
            }
        }
    }
}
