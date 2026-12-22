// SPDX-License-Identifier: GPL-3.0-only
import Foundation

public enum JSONValue: Codable, Sendable, Equatable {
    case null
    case bool(Bool)
    case int(Int64)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let b = try? container.decode(Bool.self) {
            self = .bool(b)
        } else if let i = try? container.decode(Int64.self) {
            self = .int(i)
        } else if let d = try? container.decode(Double.self) {
            self = .double(d)
        } else if let s = try? container.decode(String.self) {
            self = .string(s)
        } else if let arr = try? container.decode([JSONValue].self) {
            self = .array(arr)
        } else if let obj = try? container.decode([String: JSONValue].self) {
            self = .object(obj)
        } else {
            throw DecodingError.dataCorruptedError(
                in: container,
                debugDescription: "Unsupported JSON value"
            )
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null:
            try container.encodeNil()
        case .bool(let b):
            try container.encode(b)
        case .int(let i):
            try container.encode(i)
        case .double(let d):
            try container.encode(d)
        case .string(let s):
            try container.encode(s)
        case .array(let arr):
            try container.encode(arr)
        case .object(let obj):
            try container.encode(obj)
        }
    }

    public var stringValue: String? {
        if case .string(let s) = self { return s }
        return nil
    }

    public var boolValue: Bool? {
        if case .bool(let b) = self { return b }
        return nil
    }

    public var intValue: Int64? {
        if case .int(let i) = self { return i }
        return nil
    }

    public var objectValue: [String: JSONValue]? {
        if case .object(let o) = self { return o }
        return nil
    }
}

public struct TimeEntry: Codable, Sendable, Equatable, Identifiable {
    public let id: String
    public let project: String
    public let tags: [String]
    public let note: String?
    public let startedAt: Date
    public let endedAt: Date?
    public let meta: [String: JSONValue]

    public init(
        id: String,
        project: String,
        tags: [String] = [],
        note: String? = nil,
        startedAt: Date,
        endedAt: Date? = nil,
        meta: [String: JSONValue] = [:]
    ) {
        self.id = id
        self.project = project
        self.tags = tags
        self.note = note
        self.startedAt = startedAt
        self.endedAt = endedAt
        self.meta = meta
    }

    enum CodingKeys: String, CodingKey {
        case id
        case project
        case tags
        case note
        case startedAt = "started_at"
        case endedAt = "ended_at"
        case meta
    }

    public var isRunning: Bool {
        endedAt == nil
    }

    public func durationSecs(now: Date = Date()) -> Int {
        let end = endedAt ?? now
        return max(0, Int(end.timeIntervalSince(startedAt)))
    }
}

public struct DaemonInfo: Codable, Sendable, Equatable {
    public let version: String
    public let pid: UInt32
    public let uptimeSecs: UInt64
    public let socketPath: String
    public let configPath: String
    public let httpBind: String?

    public init(
        version: String,
        pid: UInt32,
        uptimeSecs: UInt64,
        socketPath: String,
        configPath: String,
        httpBind: String? = nil
    ) {
        self.version = version
        self.pid = pid
        self.uptimeSecs = uptimeSecs
        self.socketPath = socketPath
        self.configPath = configPath
        self.httpBind = httpBind
    }

    enum CodingKeys: String, CodingKey {
        case version
        case pid
        case uptimeSecs = "uptime_secs"
        case socketPath = "socket_path"
        case configPath = "config_path"
        case httpBind = "http_bind"
    }
}

public struct LuaStatus: Codable, Sendable, Equatable {
    public let loaded: Bool
    public let configPath: String
    public let lastReloadAt: Date?
    public let lastError: String?
    public let hookCount: Int
    public let timerCount: Int

    public init(
        loaded: Bool,
        configPath: String,
        lastReloadAt: Date? = nil,
        lastError: String? = nil,
        hookCount: Int = 0,
        timerCount: Int = 0
    ) {
        self.loaded = loaded
        self.configPath = configPath
        self.lastReloadAt = lastReloadAt
        self.lastError = lastError
        self.hookCount = hookCount
        self.timerCount = timerCount
    }

    enum CodingKeys: String, CodingKey {
        case loaded
        case configPath = "config_path"
        case lastReloadAt = "last_reload_at"
        case lastError = "last_error"
        case hookCount = "hook_count"
        case timerCount = "timer_count"
    }
}

public enum SystemPhaseKind: String, Codable, Sendable, Equatable {
    case work
    case `break`
}

public struct ActiveSystemState: Codable, Sendable, Equatable {
    public let system: String
    public let phase: String
    public let kind: SystemPhaseKind
    public let round: Int
    public let startedAt: Date
    public let endsAt: Date?
    public let paused: Bool
    public let pausedRemainingSecs: Int?
    public let nextPhase: String?
    public let awaitingAdvance: Bool
    public let project: String?

    public init(
        system: String,
        phase: String,
        kind: SystemPhaseKind,
        round: Int,
        startedAt: Date,
        endsAt: Date? = nil,
        paused: Bool = false,
        pausedRemainingSecs: Int? = nil,
        nextPhase: String? = nil,
        awaitingAdvance: Bool = false,
        project: String? = nil
    ) {
        self.system = system
        self.phase = phase
        self.kind = kind
        self.round = round
        self.startedAt = startedAt
        self.endsAt = endsAt
        self.paused = paused
        self.pausedRemainingSecs = pausedRemainingSecs
        self.nextPhase = nextPhase
        self.awaitingAdvance = awaitingAdvance
        self.project = project
    }

    enum CodingKeys: String, CodingKey {
        case system
        case phase
        case kind
        case round
        case startedAt = "started_at"
        case endsAt = "ends_at"
        case paused
        case pausedRemainingSecs = "paused_remaining_secs"
        case nextPhase = "next_phase"
        case awaitingAdvance = "awaiting_advance"
        case project
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.system = try c.decode(String.self, forKey: .system)
        self.phase = try c.decode(String.self, forKey: .phase)
        self.kind = try c.decode(SystemPhaseKind.self, forKey: .kind)
        self.round = try c.decode(Int.self, forKey: .round)
        self.startedAt = try c.decode(Date.self, forKey: .startedAt)
        self.endsAt = try c.decodeIfPresent(Date.self, forKey: .endsAt)
        self.paused = try c.decodeIfPresent(Bool.self, forKey: .paused) ?? false
        self.pausedRemainingSecs = try c.decodeIfPresent(Int.self, forKey: .pausedRemainingSecs)
        self.nextPhase = try c.decodeIfPresent(String.self, forKey: .nextPhase)
        self.awaitingAdvance = try c.decodeIfPresent(Bool.self, forKey: .awaitingAdvance) ?? false
        self.project = try c.decodeIfPresent(String.self, forKey: .project)
    }

    public func remainingSecs(now: Date = Date()) -> Int? {
        if paused {
            return pausedRemainingSecs
        }
        guard let endsAt else { return nil }
        return max(0, Int(endsAt.timeIntervalSince(now)))
    }

    public func elapsedSecs(now: Date = Date()) -> Int {
        max(0, Int(now.timeIntervalSince(startedAt)))
    }
}

public struct SystemSummary: Codable, Sendable, Equatable, Identifiable {
    public var id: String { name }
    public let name: String
    public let description: String?
    public let isDefault: Bool
    public let phases: [String]

    public init(
        name: String,
        description: String? = nil,
        isDefault: Bool = false,
        phases: [String] = []
    ) {
        self.name = name
        self.description = description
        self.isDefault = isDefault
        self.phases = phases
    }

    enum CodingKeys: String, CodingKey {
        case name
        case description
        case isDefault = "is_default"
        case phases
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.name = try c.decode(String.self, forKey: .name)
        self.description = try c.decodeIfPresent(String.self, forKey: .description)
        self.isDefault = try c.decodeIfPresent(Bool.self, forKey: .isDefault) ?? false
        self.phases = try c.decodeIfPresent([String].self, forKey: .phases) ?? []
    }
}

public struct StatusResponse: Codable, Sendable, Equatable {
    public let running: TimeEntry?
    public let elapsedSecs: Int?
    public let todayTotalSecs: Int
    public let daemon: DaemonInfo
    public let activeSystem: ActiveSystemState?

    public init(
        running: TimeEntry?,
        elapsedSecs: Int?,
        todayTotalSecs: Int,
        daemon: DaemonInfo,
        activeSystem: ActiveSystemState? = nil
    ) {
        self.running = running
        self.elapsedSecs = elapsedSecs
        self.todayTotalSecs = todayTotalSecs
        self.daemon = daemon
        self.activeSystem = activeSystem
    }

    enum CodingKeys: String, CodingKey {
        case running
        case elapsedSecs = "elapsed_secs"
        case todayTotalSecs = "today_total_secs"
        case daemon
        case activeSystem = "active_system"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.running = try c.decodeIfPresent(TimeEntry.self, forKey: .running)
        self.elapsedSecs = try c.decodeIfPresent(Int.self, forKey: .elapsedSecs)
        self.todayTotalSecs = try c.decode(Int.self, forKey: .todayTotalSecs)
        self.daemon = try c.decode(DaemonInfo.self, forKey: .daemon)
        self.activeSystem = try c.decodeIfPresent(ActiveSystemState.self, forKey: .activeSystem)
    }
}

public struct UiSnapshot: Codable, Sendable, Equatable {
    public let status: StatusResponse
    public let todayEntries: [TimeEntry]
    public let recentProjects: [String]
    public let lua: LuaStatus
    public let activeSystem: ActiveSystemState?
    public let availableSystems: [SystemSummary]

    public init(
        status: StatusResponse,
        todayEntries: [TimeEntry],
        recentProjects: [String],
        lua: LuaStatus,
        activeSystem: ActiveSystemState? = nil,
        availableSystems: [SystemSummary] = []
    ) {
        self.status = status
        self.todayEntries = todayEntries
        self.recentProjects = recentProjects
        self.lua = lua
        self.activeSystem = activeSystem
        self.availableSystems = availableSystems
    }

    enum CodingKeys: String, CodingKey {
        case status
        case todayEntries = "today_entries"
        case recentProjects = "recent_projects"
        case lua
        case activeSystem = "active_system"
        case availableSystems = "available_systems"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.status = try c.decode(StatusResponse.self, forKey: .status)
        self.todayEntries = try c.decode([TimeEntry].self, forKey: .todayEntries)
        self.recentProjects = try c.decode([String].self, forKey: .recentProjects)
        self.lua = try c.decode(LuaStatus.self, forKey: .lua)
        self.activeSystem = try c.decodeIfPresent(ActiveSystemState.self, forKey: .activeSystem)
        self.availableSystems = try c.decodeIfPresent([SystemSummary].self, forKey: .availableSystems) ?? []
    }
}

public struct EventEnvelope: Codable, Sendable, Equatable {
    public let id: String
    public let type: String
    public let ts: Date
    public let source: String
    public let payload: JSONValue

    public init(
        id: String,
        type: String,
        ts: Date,
        source: String,
        payload: JSONValue
    ) {
        self.id = id
        self.type = type
        self.ts = ts
        self.source = source
        self.payload = payload
    }
}

public struct DefaultPaths: Codable, Sendable, Equatable {
    public let configDir: String
    public let configFile: String
    public let dataDir: String
    public let dbFile: String
    public let stateDir: String
    public let socketFile: String
    public let pidFile: String
    public let logFile: String

    enum CodingKeys: String, CodingKey {
        case configDir = "config_dir"
        case configFile = "config_file"
        case dataDir = "data_dir"
        case dbFile = "db_file"
        case stateDir = "state_dir"
        case socketFile = "socket_file"
        case pidFile = "pid_file"
        case logFile = "log_file"
    }
}

public struct EnsureDaemonResult: Codable, Sendable, Equatable {
    public let started: Bool
    public let socketPath: String
}
