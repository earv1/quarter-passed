// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import XCTest
@testable import QpCore

final class FormattersTests: XCTestCase {
    func testFormatHMS() {
        XCTAssertEqual(QpFormatters.formatHMS(-5), "00:00:00")
        XCTAssertEqual(QpFormatters.formatHMS(0), "00:00:00")
        XCTAssertEqual(QpFormatters.formatHMS(59), "00:00:59")
        XCTAssertEqual(QpFormatters.formatHMS(60), "00:01:00")
        XCTAssertEqual(QpFormatters.formatHMS(3661), "01:01:01")
        XCTAssertEqual(QpFormatters.formatHMS(90_000), "25:00:00")
    }

    func testFormatCompact() {
        XCTAssertEqual(QpFormatters.formatCompact(-10), "0m")
        XCTAssertEqual(QpFormatters.formatCompact(0), "0m")
        XCTAssertEqual(QpFormatters.formatCompact(45), "0m")
        XCTAssertEqual(QpFormatters.formatCompact(720), "12m")
        XCTAssertEqual(QpFormatters.formatCompact(3600), "1h 00m")
        XCTAssertEqual(QpFormatters.formatCompact(3900), "1h 05m")
        XCTAssertEqual(QpFormatters.formatCompact(14_700), "4h 05m")
    }

    func testFormatStatusBarTitle() {
        let start = Date(timeIntervalSince1970: 1_700_000_000)
        let now = start.addingTimeInterval(3900)

        XCTAssertEqual(QpFormatters.formatStatusBarTitle(entry: nil, now: now), "")

        let shortEntry = TimeEntry(
            id: "01TEST1",
            project: "acme/api",
            startedAt: start
        )
        XCTAssertEqual(
            QpFormatters.formatStatusBarTitle(entry: shortEntry, now: now),
            "acme/api 1h 05m"
        )

        let longEntry = TimeEntry(
            id: "01TEST2",
            project: "very-long-client-project-name/backend",
            startedAt: start
        )
        let title = QpFormatters.formatStatusBarTitle(entry: longEntry, now: now)
        XCTAssertTrue(title.hasSuffix("… 1h 05m"), "Expected truncated project in '\(title)'")
    }
    func testFormatCountdown() {
        XCTAssertEqual(QpFormatters.formatCountdown(-5), "00:00")
        XCTAssertEqual(QpFormatters.formatCountdown(0), "00:00")
        XCTAssertEqual(QpFormatters.formatCountdown(59), "00:59")
        XCTAssertEqual(QpFormatters.formatCountdown(65), "01:05")
        XCTAssertEqual(QpFormatters.formatCountdown(1455), "24:15")
        XCTAssertEqual(QpFormatters.formatCountdown(3600), "1:00:00")
        XCTAssertEqual(QpFormatters.formatCountdown(3661), "1:01:01")
    }

    func testFormatStatusBarTitleWithActiveSystem() {
        let start = Date(timeIntervalSince1970: 1_700_000_000)
        let now = start.addingTimeInterval(345)
        let entry = TimeEntry(id: "01SYS1", project: "acme/api", startedAt: start)

        let workSys = ActiveSystemState(
            system: "30-30",
            phase: "focus",
            kind: .work,
            round: 1,
            startedAt: start,
            endsAt: start.addingTimeInterval(1800),
            nextPhase: "rest",
            project: "acme/api"
        )
        XCTAssertEqual(
            QpFormatters.formatStatusBarTitle(entry: entry, activeSystem: workSys, now: now),
            "acme/api · 24:15"
        )
        XCTAssertEqual(
            QpFormatters.formatStatusBarTitle(entry: nil, activeSystem: workSys, now: now),
            "Work 24:15"
        )

        let breakSys = ActiveSystemState(
            system: "30-30",
            phase: "rest",
            kind: .break,
            round: 1,
            startedAt: start,
            endsAt: start.addingTimeInterval(1800),
            nextPhase: "focus"
        )
        XCTAssertEqual(
            QpFormatters.formatStatusBarTitle(entry: nil, activeSystem: breakSys, now: now),
            "Break 24:15"
        )

        let pausedSys = ActiveSystemState(
            system: "30-30",
            phase: "focus",
            kind: .work,
            round: 1,
            startedAt: start,
            endsAt: nil,
            paused: true,
            pausedRemainingSecs: 900,
            nextPhase: "rest"
        )
        XCTAssertEqual(
            QpFormatters.formatStatusBarTitle(entry: entry, activeSystem: pausedSys, now: now),
            "⏸ 15:00"
        )

        let flowtimeSys = ActiveSystemState(
            system: "flowtime",
            phase: "focus",
            kind: .work,
            round: 1,
            startedAt: start,
            endsAt: nil,
            nextPhase: "break"
        )
        XCTAssertEqual(
            QpFormatters.formatStatusBarTitle(
                entry: entry,
                activeSystem: flowtimeSys,
                now: start.addingTimeInterval(750)
            ),
            "acme/api · 12m"
        )
    }

    func testParseQuickInput() {
        let parsed = QpFormatters.parseQuickInput("  acme/api #rust #macos #rust  ")
        XCTAssertEqual(parsed.project, "acme/api")
        XCTAssertEqual(parsed.tags, ["rust", "macos"])

        let plain = QpFormatters.parseQuickInput("quarter-passed")
        XCTAssertEqual(plain.project, "quarter-passed")
        XCTAssertEqual(plain.tags, [])
    }
}
