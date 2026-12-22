// SPDX-License-Identifier: GPL-3.0-only
import Foundation
import XCTest
@testable import QpCore

final class QpBridgeTests: XCTestCase {
    func testDefaultPathsAcrossFFI() throws {
        let paths = try QpClient.defaultPaths()
        XCTAssertFalse(paths.configDir.isEmpty)
        XCTAssertTrue(paths.configFile.hasSuffix("init.lua"), "Expected init.lua suffix: \(paths.configFile)")
        XCTAssertTrue(paths.dbFile.hasSuffix("quarter-passed.db"), "Expected db suffix: \(paths.dbFile)")
        XCTAssertTrue(paths.socketFile.hasSuffix("qp.sock"), "Expected sock suffix: \(paths.socketFile)")
        XCTAssertTrue(paths.pidFile.hasSuffix("qp.pid"), "Expected pid suffix: \(paths.pidFile)")
        XCTAssertTrue(paths.logFile.hasSuffix("daemon.log"), "Expected log suffix: \(paths.logFile)")
    }

    func testDemoPreviewSnapshotAcrossFFI() throws {
        let snap = try QpClient.demoPreviewSnapshot()

        let running = try XCTUnwrap(snap.status.running)
        XCTAssertEqual(running.id, "01DEMO00000000000000000004")
        XCTAssertEqual(running.project, "quarter-passed")
        XCTAssertEqual(running.tags, ["rust", "macos"])
        XCTAssertEqual(running.note, "Building native menu bar UI")
        XCTAssertNil(running.endedAt)
        XCTAssertEqual(running.meta["source"], .string("demo"))

        XCTAssertEqual(snap.status.elapsedSecs, 1800)
        XCTAssertEqual(snap.status.todayTotalSecs, 14_700)
        XCTAssertEqual(snap.status.daemon.pid, 4242)
        XCTAssertEqual(snap.status.daemon.httpBind, "127.0.0.1:4715")

        XCTAssertEqual(snap.todayEntries.count, 4)
        XCTAssertEqual(snap.recentProjects, ["quarter-passed", "acme/api", "docs/handbook", "ops/infra"])

        XCTAssertTrue(snap.lua.loaded)
        XCTAssertNil(snap.lua.lastError)
        XCTAssertNotNil(snap.lua.lastReloadAt)
        XCTAssertEqual(snap.lua.hookCount, 3)
        XCTAssertEqual(snap.lua.timerCount, 1)
        let activeSystem = try XCTUnwrap(snap.activeSystem)
        XCTAssertEqual(activeSystem.system, "30-30")
        XCTAssertEqual(activeSystem.kind, .work)
        XCTAssertEqual(activeSystem.round, 2)
        XCTAssertEqual(snap.status.activeSystem, activeSystem)

        let systemNames = snap.availableSystems.map(\.name)
        XCTAssertTrue(systemNames.contains("30-30"), "Expected 30-30 in \(systemNames)")
        XCTAssertTrue(systemNames.contains("pomodoro"), "Expected pomodoro in \(systemNames)")
    }
}
