// SPDX-License-Identifier: GPL-3.0-only
import CQpFFI
import Foundation

private struct RpcRequestPayload<P: Encodable>: Encodable {
    let method: String
    let params: P
}

private struct EmptyParams: Encodable {}

private struct NewEntryParams: Encodable {
    let project: String
    let tags: [String]
    let note: String?
}

private struct StartParams: Encodable {
    let entry: NewEntryParams
    let autoStop: Bool

    enum CodingKeys: String, CodingKey {
        case entry
        case autoStop = "auto_stop"
    }
}

private struct StopParams: Encodable {
    let note: String?
    let reason: String?
}

private struct SwitchParams: Encodable {
    let entry: NewEntryParams
}
private struct SystemStartParams: Encodable {
    let system: String?
    let project: String?
    let tags: [String]
    let note: String?
}


private struct EmitRequestPayload: Encodable {
    let type: String
    let source: String?
    let payload: JSONValue
}

private struct SubscribedAck: Decodable {
    let subscribed: Bool
}

private struct UnsubscribedAck: Decodable {
    let unsubscribed: Bool
}

private final class SubscriptionBox: @unchecked Sendable {
    let handler: @Sendable (EventEnvelope) -> Void

    init(_ handler: @escaping @Sendable (EventEnvelope) -> Void) {
        self.handler = handler
    }
}

private func qpEventCallbackTrampoline(
    userData: UnsafeMutableRawPointer?,
    eventJsonUtf8: UnsafePointer<CChar>?
) {
    guard let userData, let eventJsonUtf8 else { return }
    let box = Unmanaged<SubscriptionBox>.fromOpaque(userData).takeUnretainedValue()
    let raw = String(cString: eventJsonUtf8)
    guard let event = try? RustBridge.makeDecoder().decode(EventEnvelope.self, from: Data(raw.utf8)) else {
        return
    }
    box.handler(event)
}

public final class QpClient: @unchecked Sendable {
    public struct InitConfig: Encodable, Sendable {
        public let socketPath: String?
        public let daemonBin: String?
        public let configPath: String?
        public let dataDir: String?

        public init(
            socketPath: String? = nil,
            daemonBin: String? = nil,
            configPath: String? = nil,
            dataDir: String? = nil
        ) {
            self.socketPath = socketPath
            self.daemonBin = daemonBin
            self.configPath = configPath
            self.dataDir = dataDir
        }
    }

    private let handle: OpaquePointer
    private let subLock = NSLock()
    private var callbackBox: Unmanaged<SubscriptionBox>?

    public init(config: InitConfig = InitConfig()) throws {
        let data = try RustBridge.makeEncoder().encode(config)
        guard let initStr = String(data: data, encoding: .utf8) else {
            throw RustFFIError(kind: "encode", message: "Failed to encode QpClient.InitConfig")
        }
        guard let ptr = initStr.withCString({ qp_client_new($0) }) else {
            throw RustFFIError(kind: "init_failed", message: "qp_client_new returned null handle")
        }
        self.handle = ptr
    }

    deinit {
        subLock.lock()
        let oldBox = callbackBox
        callbackBox = nil
        subLock.unlock()

        _ = try? RustBridge.callHandleVoidJSON(handle, qp_client_unsubscribe) as UnsubscribedAck
        oldBox?.release()
        qp_client_free(handle)
    }

    public static func defaultPaths() throws -> DefaultPaths {
        try RustBridge.callVoidJSON(qp_default_paths)
    }

    public static func demoPreviewSnapshot() throws -> UiSnapshot {
        try RustBridge.callVoidJSON(qp_demo_preview_snapshot)
    }

    public func ensureDaemon() throws -> EnsureDaemonResult {
        try RustBridge.callHandleVoidJSON(handle, qp_client_ensure_daemon)
    }

    public func snapshot() throws -> UiSnapshot {
        try RustBridge.callHandleVoidJSON(handle, qp_client_snapshot)
    }

    public func start(
        project: String,
        tags: [String] = [],
        note: String? = nil,
        autoStop: Bool = true
    ) throws -> TimeEntry {
        let req = RpcRequestPayload(
            method: "start",
            params: StartParams(
                entry: NewEntryParams(project: project, tags: tags, note: note),
                autoStop: autoStop
            )
        )
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func stop(note: String? = nil, reason: String? = nil) throws -> TimeEntry {
        let req = RpcRequestPayload(
            method: "stop",
            params: StopParams(note: note, reason: reason)
        )
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func switchEntry(
        project: String,
        tags: [String] = [],
        note: String? = nil
    ) throws -> TimeEntry {
        let req = RpcRequestPayload(
            method: "switch",
            params: SwitchParams(
                entry: NewEntryParams(project: project, tags: tags, note: note)
            )
        )
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func reload() throws -> LuaStatus {
        let req = RpcRequestPayload(method: "reload", params: EmptyParams())
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }
    public func systemList() throws -> [SystemSummary] {
        let req = RpcRequestPayload(method: "system.list", params: EmptyParams())
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func systemStatus() throws -> ActiveSystemState? {
        let req = RpcRequestPayload(method: "system.status", params: EmptyParams())
        return try RustBridge.callHandleOptionalJSON(handle, qp_client_rpc, req: req)
    }

    public func systemStart(
        system: String?,
        project: String? = nil,
        tags: [String] = [],
        note: String? = nil
    ) throws -> ActiveSystemState {
        let req = RpcRequestPayload(
            method: "system.start",
            params: SystemStartParams(system: system, project: project, tags: tags, note: note)
        )
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func systemSkip() throws -> ActiveSystemState {
        let req = RpcRequestPayload(method: "system.skip", params: EmptyParams())
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func systemPause() throws -> ActiveSystemState {
        let req = RpcRequestPayload(method: "system.pause", params: EmptyParams())
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func systemResume() throws -> ActiveSystemState {
        let req = RpcRequestPayload(method: "system.resume", params: EmptyParams())
        return try RustBridge.callHandleJSON(handle, qp_client_rpc, req: req)
    }

    public func systemStop() throws -> ActiveSystemState? {
        let req = RpcRequestPayload(method: "system.stop", params: EmptyParams())
        return try RustBridge.callHandleOptionalJSON(handle, qp_client_rpc, req: req)
    }


    @discardableResult
    public func emit(
        type: String,
        source: String? = nil,
        payload: JSONValue = .object([:])
    ) throws -> EventEnvelope {
        let req = EmitRequestPayload(type: type, source: source, payload: payload)
        return try RustBridge.callHandleJSON(handle, qp_client_emit, req: req)
    }

    public func subscribe(
        patterns: [String],
        onEvent: @escaping @Sendable (EventEnvelope) -> Void
    ) throws {
        let patternsData = try RustBridge.makeEncoder().encode(patterns)
        guard let patternsStr = String(data: patternsData, encoding: .utf8) else {
            throw RustFFIError(kind: "encode", message: "Failed to encode subscribe patterns")
        }

        // Stop any existing Rust subscriber before releasing the previous callback box.
        _ = try? RustBridge.callHandleVoidJSON(handle, qp_client_unsubscribe) as UnsubscribedAck

        let newBox = Unmanaged.passRetained(SubscriptionBox(onEvent))

        subLock.lock()
        let previousBox = callbackBox
        callbackBox = newBox
        subLock.unlock()
        previousBox?.release()

        do {
            let _: SubscribedAck = try patternsStr.withCString { cPatterns in
                try RustBridge.decodeEnvelope(
                    qp_client_subscribe(
                        handle,
                        cPatterns,
                        qpEventCallbackTrampoline,
                        newBox.toOpaque()
                    )
                )
            }
        } catch {
            subLock.lock()
            if callbackBox?.toOpaque() == newBox.toOpaque() {
                callbackBox = nil
            }
            subLock.unlock()
            newBox.release()
            throw error
        }
    }

    public func unsubscribe() throws {
        let _: UnsubscribedAck = try RustBridge.callHandleVoidJSON(handle, qp_client_unsubscribe)

        subLock.lock()
        let oldBox = callbackBox
        callbackBox = nil
        subLock.unlock()
        oldBox?.release()
    }
}
