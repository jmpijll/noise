import CryptoKit
import Darwin
import Foundation

/// One encrypted object per origin. The public prefix permits rejecting an
/// old server identity before downloading, and is also authenticated as AAD.
struct OfflineFiles: Sendable {
    let directory: URL
    private static let maximum = OfflineManifest.maxTotal + 1024 * 1024

    static var local: OfflineFiles {
        let root = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return OfflineFiles(directory: root.appendingPathComponent("Noise/OfflineClient", isDirectory: true))
    }

    func file(_ origin: ServerOrigin) -> URL {
        directory.appendingPathComponent(OfflineManifest.digest(Data(origin.key.utf8)))
    }

    private func binding(_ origin: ServerOrigin, _ pin: String) -> Data {
        Data(SHA256.hash(data: Data("Noise static client v1\0\(origin.key)\0\(pin)".utf8)))
    }

    func remove(_ origin: ServerOrigin) { unlink(file(origin).path) }

    func discardOtherPin(_ origin: ServerOrigin, pin: String) {
        let fd = open(file(origin).path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { return }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? handle.close() }
        if let prefix = try? handle.read(upToCount: 32), prefix != binding(origin, pin) { remove(origin) }
    }

    /// The potentially expensive work stays off the main actor. Only the
    /// final rename runs with the registration and current-session check.
    func stage(_ shell: OfflineShell, for origin: ServerOrigin, session: OfflineSession) async throws -> URL {
        _ = try shell.document() // Never publish a set that cannot bootstrap.
        try Task.checkCancellation()
        let encoder = PropertyListEncoder()
        encoder.outputFormat = .binary
        let aad = binding(origin, session.pin)
        let data = try encoder.encode(shell)
        guard data.count <= Self.maximum - 60,
              let sealed = try AES.GCM.seal(data, using: session.key, authenticating: aad).combined
        else { throw OfflineError.invalid }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        var folder = directory, values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? folder.setResourceValues(values)
        let tmp = directory.appendingPathComponent(".\(UUID().uuidString)")
        do {
            try (aad + sealed).write(to: tmp, options: .withoutOverwriting)
            guard chmod(tmp.path, 0o600) == 0 else { throw OfflineError.invalid }
            return tmp
        } catch {
            unlink(tmp.path)
            throw error
        }
    }

    func read(_ origin: ServerOrigin, session: OfflineSession) async throws -> OfflineDocument {
        let fd = open(file(origin).path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { throw OfflineError.invalid }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        defer { try? handle.close() }
        var info = stat()
        let aad = binding(origin, session.pin)
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
              (60...Self.maximum).contains(Int(info.st_size)),
              let bytes = try handle.read(upToCount: Int(info.st_size) + 1), bytes.count == info.st_size,
              bytes.prefix(32) == aad else { throw OfflineError.invalid }
        let box = try AES.GCM.SealedBox(combined: bytes.dropFirst(32))
        let plain = try AES.GCM.open(box, using: session.key, authenticating: aad)
        return try PropertyListDecoder().decode(OfflineShell.self, from: plain).document()
    }
}

/// Cancellation saves work. A separate per-origin generation protects both
/// reads and publication against late completions, including a removed and
/// immediately re-added server.
@MainActor
final class OfflineClients {
    typealias Credentials = (ServerOrigin, Bool) async throws -> OfflineSession?
    typealias Download = (ServerOrigin, OfflineSession) async throws -> OfflineShell
    private let files: OfflineFiles
    private let credentials: Credentials
    private let download: Download
    private var generation = [ServerOrigin: UUID]()
    private var jobs = [ServerOrigin: Task<Void, Never>]()
    private var blocked = Set<ServerOrigin>()
    private var cached = [ServerOrigin: String]()
    private var lastHint = [ServerOrigin: TimeInterval]()

    init(files: OfflineFiles = .local, credentials: @escaping Credentials,
         download: @escaping Download = OfflineDownload.network) {
        self.files = files
        self.credentials = credentials
        self.download = download
    }

    func stop(_ origin: ServerOrigin) {
        generation[origin] = UUID()
        jobs.removeValue(forKey: origin)?.cancel()
        lastHint[origin] = nil
    }

    func stopAll() {
        for origin in Array(jobs.keys) { stop(origin) }
    }

    func clear(_ origin: ServerOrigin) {
        stop(origin)
        cached[origin] = nil
        blocked.insert(origin)
        files.remove(origin)
    }

    func expire(_ origin: ServerOrigin) {
        if !blocked.contains(origin) || jobs[origin] != nil { clear(origin) }
    }

    func sessionSaved(_ origin: ServerOrigin, saved: KeychainSessionVault.Saved, json: String) {
        guard saved.kept, let expires = saved.expiresAt, expires > Date().timeIntervalSince1970 * 1000,
              let fields = try? JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any],
              let pin = (fields["pin"] as? String)?.lowercased(), OfflineManifest.hex(pin, count: 64)
        else { clear(origin); return }
        files.discardOtherPin(origin, pin: pin)
        prepare(origin)
    }

    /// Also bootstrap sessions saved by versions before offline launch.
    func prepareIfMissing(_ origin: ServerOrigin) {
        guard jobs[origin] == nil, !FileManager.default.fileExists(atPath: files.file(origin).path) else { return }
        prepare(origin)
    }

    @discardableResult
    func prepare(_ origin: ServerOrigin, build: String? = nil) -> Task<Void, Never>? {
        guard origin.url.scheme == "https" else { return nil }
        if let build {
            guard OfflineManifest.hex(build, count: 16), cached[origin] != build, jobs[origin] == nil,
                  ProcessInfo.processInfo.systemUptime - (lastHint[origin] ?? -.infinity) >= 30 else { return nil }
        }
        stop(origin)
        if build != nil { lastHint[origin] = ProcessInfo.processInfo.systemUptime }
        let id = generation[origin]
        let job = Task { [self] in
            defer { if generation[origin] == id { jobs[origin] = nil } }
            do {
                let session = try await credentials(origin, true)
                guard generation[origin] == id, !Task.isCancelled else { return }
                guard let auth = session, auth.valid() else { clear(origin); return }
                files.discardOtherPin(origin, pin: auth.pin)
                let shell = try await download(origin, auth)
                guard generation[origin] == id, !Task.isCancelled, auth.valid() else { return }
                let tmp = try await files.stage(shell, for: origin, session: auth)
                defer { unlink(tmp.path) }
                let current = try await credentials(origin, false)
                guard generation[origin] == id, !Task.isCancelled else { return }
                guard let live = current, live.valid(), live.pin == auth.pin else { clear(origin); return }
                guard auth.matches(live) else { return }
                guard rename(tmp.path, files.file(origin).path) == 0 else { return }
                blocked.remove(origin)
                cached[origin] = shell.manifest.version
            } catch OfflineError.refused {
                if generation[origin] == id { clear(origin) }
            } catch {
                // Outages, partial downloads and unrecognised builds leave
                // the previous complete set available.
            }
        }
        jobs[origin] = job
        return job
    }

    func document(_ origin: ServerOrigin) async -> OfflineDocument? {
        guard origin.url.scheme == "https", !blocked.contains(origin),
              FileManager.default.fileExists(atPath: files.file(origin).path) else { return nil }
        let id = generation[origin]
        do {
            let session = try await credentials(origin, false)
            guard generation[origin] == id else { return nil }
            guard let session, session.valid() else { clear(origin); return nil }
            files.discardOtherPin(origin, pin: session.pin)
            let result = try await files.read(origin, session: session)
            guard generation[origin] == id, !Task.isCancelled else { return nil }
            let live = try await credentials(origin, false)
            guard generation[origin] == id, !Task.isCancelled else { return nil }
            guard let live, live.valid(), session.matches(live) else { clear(origin); return nil }
            return result
        } catch { return nil }
    }
}
