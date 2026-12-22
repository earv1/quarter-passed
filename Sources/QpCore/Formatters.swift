// SPDX-License-Identifier: GPL-3.0-only
import Foundation

public enum QpFormatters {
    public static func formatHMS(_ secs: Int) -> String {
        let clamped = max(0, secs)
        let hours = clamped / 3600
        let minutes = (clamped % 3600) / 60
        let seconds = clamped % 60
        return String(format: "%02d:%02d:%02d", hours, minutes, seconds)
    }

    public static func formatCompact(_ secs: Int) -> String {
        let clamped = max(0, secs)
        let totalMinutes = clamped / 60
        let hours = totalMinutes / 60
        let minutes = totalMinutes % 60
        if hours > 0 {
            return String(format: "%dh %02dm", hours, minutes)
        }
        return "\(minutes)m"
    }

    public static func formatCountdown(_ secs: Int) -> String {
        let clamped = max(0, secs)
        let hours = clamped / 3600
        let minutes = (clamped % 3600) / 60
        let seconds = clamped % 60
        if hours > 0 {
            return String(format: "%d:%02d:%02d", hours, minutes, seconds)
        }
        return String(format: "%02d:%02d", minutes, seconds)
    }

    public static func formatStatusBarTitle(
        entry: TimeEntry?,
        activeSystem: ActiveSystemState? = nil,
        now: Date = Date()
    ) -> String {
        if let sys = activeSystem {
            let timer: String
            if let rem = sys.remainingSecs(now: now) {
                timer = formatCountdown(rem)
            } else {
                timer = formatCompact(sys.elapsedSecs(now: now))
            }
            if sys.paused {
                return "⏸ \(timer)"
            }
            if sys.kind == .break {
                return "Break \(timer)"
            }
            if let entry {
                return "\(truncateProject(entry.project, maxLength: 14)) · \(timer)"
            }
            return "Work \(timer)"
        }
        guard let entry else { return "" }
        let elapsed = entry.durationSecs(now: now)
        let project = truncateProject(entry.project, maxLength: 18)
        return "\(project) \(formatCompact(elapsed))"
    }

    public static func formatTimeSpan(
        start: Date,
        end: Date?,
        timeZone: TimeZone = .current
    ) -> String {
        let f = DateFormatter()
        f.dateFormat = "HH:mm"
        f.timeZone = timeZone
        let startStr = f.string(from: start)
        if let end {
            return "\(startStr)–\(f.string(from: end))"
        }
        return "\(startStr)–now"
    }

    public static func parseQuickInput(_ raw: String) -> (project: String, tags: [String]) {
        let tokens = raw
            .split(whereSeparator: { $0.isWhitespace })
            .map(String.init)
        var projectParts: [String] = []
        var tags: [String] = []
        for token in tokens {
            if token.hasPrefix("#"), token.count > 1 {
                let tag = String(token.dropFirst())
                if !tags.contains(tag) {
                    tags.append(tag)
                }
            } else {
                projectParts.append(token)
            }
        }
        return (projectParts.joined(separator: " ").trimmingCharacters(in: .whitespaces), tags)
    }

    private static func truncateProject(_ project: String, maxLength: Int) -> String {
        guard project.count > maxLength, maxLength > 1 else { return project }
        return String(project.prefix(maxLength - 1)) + "…"
    }
}
