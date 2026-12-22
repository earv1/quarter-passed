// SPDX-License-Identifier: GPL-3.0-only
import CQpFFI
import Foundation

public struct RustFFIError: Error, LocalizedError, Sendable, Equatable {
    public let kind: String
    public let message: String

    public init(kind: String, message: String) {
        self.kind = kind
        self.message = message
    }

    public var errorDescription: String? { message }
}

private struct RustEnvelope<T: Decodable>: Decodable {
    let ok: T?
    let err: RustErrorPayload?
}

private struct RustErrorPayload: Decodable {
    let kind: String
    let message: String
}

enum RustBridge {
    private static let formatterLock = NSLock()

    private static let isoWithFractional: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()

    private static let isoStandard: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()

    static func formatISO8601(_ date: Date) -> String {
        formatterLock.lock()
        defer { formatterLock.unlock() }
        return isoWithFractional.string(from: date)
    }

    static func parseISO8601(_ raw: String) -> Date? {
        formatterLock.lock()
        defer { formatterLock.unlock() }
        if let d = isoWithFractional.date(from: raw) ?? isoStandard.date(from: raw) {
            return d
        }
        // Handle Rust chrono RFC3339 strings with >3 fractional digits (microseconds/nanoseconds).
        guard let dotIdx = raw.firstIndex(of: ".") else { return nil }
        let afterDot = raw.index(after: dotIdx)
        var fracEnd = afterDot
        while fracEnd < raw.endIndex, raw[fracEnd].isNumber {
            fracEnd = raw.index(after: fracEnd)
        }
        let frac = raw[afterDot..<fracEnd]
        guard frac.count > 3 else { return nil }
        let truncated = String(raw[..<afterDot]) + String(frac.prefix(3)) + String(raw[fracEnd...])
        return isoWithFractional.date(from: truncated)
    }

    static func makeEncoder() -> JSONEncoder {
        let enc = JSONEncoder()
        enc.dateEncodingStrategy = .custom { date, encoder in
            var container = encoder.singleValueContainer()
            try container.encode(formatISO8601(date))
        }
        return enc
    }

    static func makeDecoder() -> JSONDecoder {
        let dec = JSONDecoder()
        dec.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let str = try container.decode(String.self)
            if let d = parseISO8601(str) {
                return d
            }
            throw DecodingError.dataCorruptedError(
                in: container,
                debugDescription: "Invalid ISO8601 date: \(str)"
            )
        }
        return dec
    }

    static func decodeEnvelope<Res: Decodable>(_ ptr: UnsafeMutablePointer<CChar>?) throws -> Res {
        guard let ptr else {
            throw RustFFIError(kind: "null_response", message: "FFI returned null pointer")
        }
        defer { qp_string_free(ptr) }
        let jsonStr = String(cString: ptr)
        let data = Data(jsonStr.utf8)
        let env = try makeDecoder().decode(RustEnvelope<Res>.self, from: data)
        if let err = env.err {
            throw RustFFIError(kind: err.kind, message: err.message)
        }
        guard let ok = env.ok else {
            throw RustFFIError(kind: "empty_response", message: "FFI envelope missing 'ok' and 'err'")
        }
        return ok
    }

    static func callJSON<Req: Encodable, Res: Decodable>(
        _ fn: (UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>?,
        req: Req
    ) throws -> Res {
        let data = try makeEncoder().encode(req)
        guard let reqStr = String(data: data, encoding: .utf8) else {
            throw RustFFIError(kind: "encode", message: "Failed to encode request as UTF-8")
        }
        return try reqStr.withCString { cStr in
            try decodeEnvelope(fn(cStr))
        }
    }

    static func callVoidJSON<Res: Decodable>(
        _ fn: () -> UnsafeMutablePointer<CChar>?
    ) throws -> Res {
        try decodeEnvelope(fn())
    }

    static func callHandleJSON<Req: Encodable, Res: Decodable>(
        _ handle: OpaquePointer,
        _ fn: (OpaquePointer?, UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>?,
        req: Req
    ) throws -> Res {
        let data = try makeEncoder().encode(req)
        guard let reqStr = String(data: data, encoding: .utf8) else {
            throw RustFFIError(kind: "encode", message: "Failed to encode request as UTF-8")
        }
        return try reqStr.withCString { cStr in
            try decodeEnvelope(fn(handle, cStr))
        }
    }

    static func decodeOptionalEnvelope<Res: Decodable>(_ ptr: UnsafeMutablePointer<CChar>?) throws -> Res? {
        guard let ptr else {
            throw RustFFIError(kind: "null_response", message: "FFI returned null pointer")
        }
        defer { qp_string_free(ptr) }
        let jsonStr = String(cString: ptr)
        let data = Data(jsonStr.utf8)
        let env = try makeDecoder().decode(RustEnvelope<Res>.self, from: data)
        if let err = env.err {
            throw RustFFIError(kind: err.kind, message: err.message)
        }
        return env.ok
    }

    static func callHandleOptionalJSON<Req: Encodable, Res: Decodable>(
        _ handle: OpaquePointer,
        _ fn: (OpaquePointer?, UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>?,
        req: Req
    ) throws -> Res? {
        let data = try makeEncoder().encode(req)
        guard let reqStr = String(data: data, encoding: .utf8) else {
            throw RustFFIError(kind: "encode", message: "Failed to encode request as UTF-8")
        }
        return try reqStr.withCString { cStr in
            try decodeOptionalEnvelope(fn(handle, cStr))
        }
    }

    static func callHandleVoidJSON<Res: Decodable>(
        _ handle: OpaquePointer,
        _ fn: (OpaquePointer?) -> UnsafeMutablePointer<CChar>?
    ) throws -> Res {
        try decodeEnvelope(fn(handle))
    }
}
