import CryptoKit
import Foundation

enum OfflineError: Error, Equatable {
    /// Only a definite refusal or a different pin invalidates a good previous download.
    case refused, invalid
}

struct OfflineSession: Sendable {
    let token: String
    let pin: String
    let expires: Double
    let key: SymmetricKey

    func valid(at date: Date = Date()) -> Bool { expires > date.timeIntervalSince1970 * 1000 }

    func matches(_ other: OfflineSession) -> Bool {
        pin == other.pin && token == other.token && key == other.key && expires == other.expires
    }
}

/// The addresses in sw.js are NOT URLs to follow. Accept only the client's
/// static namespace, and construct every request relative to our own server.
struct OfflineManifest: Codable, Sendable {
    static let maxFiles = 192
    static let maxFile = 8 * 1024 * 1024
    static let maxTotal = 24 * 1024 * 1024
    static let maxLine = 64 * 1024
    static let page = "/client/"
    let version: String
    let files: [String]
    let hashes: [String: String]

    static func hex(_ value: String, count: Int) -> Bool {
        value.utf8.count == count && value.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    static func digest(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    static func parse(_ line: Data) throws -> Self {
        let start = Data("self.NOISE_SHELL = ".utf8)
        guard line.count <= maxLine, line.starts(with: start), line.last == 59,
              let manifest = try? JSONDecoder().decode(Self.self, from: line.dropFirst(start.count).dropLast())
        else { throw OfflineError.invalid }
        try manifest.validate()
        return manifest
    }

    func validate() throws {
        guard Self.hex(version, count: 16), files.count <= Self.maxFiles,
              files.contains(Self.page), files.contains("/client/app.mjs"),
              Set(files).count == files.count, Set(files) == Set(hashes.keys),
              files.allSatisfy({ Self.mime($0) != nil && Self.hex(hashes[$0] ?? "", count: 64) })
        else { throw OfflineError.invalid }
    }

    static func mime(_ path: String) -> String? {
        switch path {
        case page: return "text/html"
        case "/offline.mjs", "/client/vendor/mediabunny.min.mjs", "/client/shell.js",
             "/client/themes.js", "/client/palette.js", "/client/voice-ns-worklet.js": return "text/javascript"
        case "/client/manifest.webmanifest": return "application/manifest+json"
        case "/client/fastenhancer-tiny-simd.wasm", "/client/fastenhancer-tiny-scalar.wasm": return "application/wasm"
        case "/client/fastenhancer-tiny.bin": return "application/octet-stream"
        case "/client/icon.svg", "/client/wordmark.svg", "/client/portraits.svg": return "image/svg+xml"
        case "/client/icon-192.png", "/client/icon-512.png", "/client/icon-maskable-512.png",
             "/client/apple-touch-icon.png": return "image/png"
        case "/client/Figtree-OFL.txt", "/client/JetBrainsMono-OFL.txt": return "text/plain"
        default:
            guard path.utf8.count <= 100,
                  path.range(of: #"\A/client/[a-zA-Z0-9][a-zA-Z0-9_-]*\.(mjs|css|woff2)\z"#,
                             options: .regularExpression) != nil else { return nil }
            if path.hasSuffix(".mjs") { return "text/javascript" }
            return path.hasSuffix(".css") ? "text/css" : "font/woff2"
        }
    }

    func address(_ path: String) -> String {
        path == Self.page ? path : "/client/v/" + version + path
    }

    func check(_ bytes: Data, path: String, remaining: Int) throws {
        guard !bytes.isEmpty, bytes.count <= min(Self.maxFile, remaining),
              Self.digest(bytes) == hashes[path] else { throw OfflineError.invalid }
    }
}

/// Only the verified public responses and the page's original policy. No
/// request headers, cookies, account response, session or server metadata.
struct OfflineShell: Codable, Sendable {
    let manifest: OfflineManifest
    let assets: [String: Data]
    let csp: String

    func validate() throws {
        try manifest.validate()
        guard assets.count == manifest.files.count else { throw OfflineError.invalid }
        var remaining = OfflineManifest.maxTotal
        for path in manifest.files {
            guard let data = assets[path] else { throw OfflineError.invalid }
            try manifest.check(data, path: path, remaining: remaining)
            remaining -= data.count
        }
    }

    func text(_ path: String) throws -> String {
        guard let data = assets[path], let text = String(data: data, encoding: .utf8) else { throw OfflineError.invalid }
        return text
    }
}
