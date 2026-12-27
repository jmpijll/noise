import CryptoKit
import Foundation

/// One launcher sheet owns one staged encrypted file. The file is never
/// reopened after selection, even if it is replaced during a prompt.
@MainActor
final class IdentityRecovery {
    private struct Staged {
        let token = UUID()
        let bytes: Data
        let expires: Double
        var failures = 0
    }

    private let identity: NoiseIdentity
    private let now: () -> Double
    private let send: (BackupRequest) async throws -> Data
    private var staged: Staged?
    private var active: UUID?
    private var worker: Task<Data, Error>?

    init(identity: NoiseIdentity, now: @escaping () -> Double = { ProcessInfo.processInfo.systemUptime },
         send: @escaping (BackupRequest) async throws -> Data = BackupPipe.send) {
        self.identity = identity
        self.now = now
        self.send = send
    }

    func cancelNoiseIdRestore() {
        active = nil
        staged = nil
        worker?.cancel()
    }

    private func start() throws -> (UUID, NoiseIdentity.Current) {
        guard active == nil, worker == nil, !Task.isCancelled else { throw CancellationError() }
        let id = UUID()
        active = id
        return (id, { [weak self] in self?.active == id && !Task.isCancelled })
    }

    private func run(_ request: BackupRequest, current: NoiseIdentity.Current) async throws -> Data {
        guard current() else { throw CancellationError() }
        let job = Task { [send] in try await send(request) }
        worker = job
        defer { worker = nil }
        return try await withTaskCancellationHandler {
            try await job.value
        } onCancel: { job.cancel() }
    }

    static func validate(_ passphrase: String, confirmation: String) throws {
        guard passphrase.utf8.count <= 1024 else { throw BackupError.tooLong }
        guard passphrase.unicodeScalars.count >= 12, passphrase.contains(where: { !$0.isWhitespace })
        else { throw BackupError.weakPassphrase }
        // Swift String equality normalizes. Argon2id consumes the exact bytes.
        guard passphrase.utf8.elementsEqual(confirmation.utf8) else { throw BackupError.mismatch }
    }

    func backupNoiseId(to url: URL, passphrase: String) async throws {
        try Self.validate(passphrase, confirmation: passphrase)
        let (id, current) = try start()
        defer { if active == id { active = nil } }
        let destination = try BackupFile.Destination(url)
        let request = try await identity.exportRequest(passphrase: passphrase, current: current)
        let encrypted = try await run(request, current: current)
        guard current() else { throw CancellationError() }
        try await destination.write(encrypted, current: current)
    }

    func chooseNoiseIdBackup(_ url: URL) async throws -> UUID {
        let (id, current) = try start()
        defer { if active == id { active = nil } }
        let bytes = try await BackupFile.read(url)
        _ = try await run(BackupRequest(.check, body: bytes), current: current)
        guard current() else { throw CancellationError() }
        let selection = Staged(bytes: bytes, expires: now() + 600)
        staged = selection
        return selection.token
    }

    func restoreNoiseId(_ token: UUID, passphrase: String,
                        confirm: (String, String) async -> Bool) async throws -> String {
        let (id, current) = try start()
        defer { if active == id { active = nil } }
        guard var file = staged, token == file.token else { throw BackupError.expired }
        let valid: NoiseIdentity.Current = { [self, expires = file.expires] in
            current() && staged?.token == token && now() < expires
        }
        guard valid() else { staged = nil; throw BackupError.expired }
        guard !passphrase.isEmpty else { throw BackupError.wrongPassphrase }
        let request = try BackupRequest(.restore, passphrase: passphrase, body: file.bytes)
        var keys: Data
        do {
            keys = try await run(request, current: valid)
        } catch BackupError.wrongPassphrase {
            file.failures += 1
            guard valid(), file.failures < 10 else { staged = nil; throw BackupError.expired }
            staged = file
            throw BackupError.wrongPassphrase
        } catch {
            if current() { staged = nil }
            throw error
        }
        defer {
            keys.resetBytes(in: keys.indices)
            if staged?.token == token { staged = nil }
        }
        guard valid() else { throw BackupError.expired }
        guard keys.count == 64, let key = try? Curve25519.Signing.PrivateKey(rawRepresentation: keys.prefix(32)),
              key.publicKey.rawRepresentation == keys.suffix(32) else { throw BackupError.invalidFile }
        keys.resetBytes(in: keys.indices)
        return try await identity.install(IdentityRecord(key: key), current: valid, confirm: confirm)
    }
}
