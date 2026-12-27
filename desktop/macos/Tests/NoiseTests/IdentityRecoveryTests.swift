import CryptoKit
import XCTest
@testable import Noise

@MainActor
final class IdentityRecoveryTests: XCTestCase {
    private let memory = IdentityMemory()
    private lazy var id = NoiseIdentity(vault: IdentityVault(backend: memory))
    private var now = 100.0
    private var fail: BackupError?
    private var badKey = false
    private var duringJob: () async throws -> Void = {}
    private var operations: [BackupRequest.Operation] = []
    private let password = "twelve words on a clear day"
    private let encrypted = Data("synthetic ciphertext".utf8)
    private lazy var recovery = IdentityRecovery(identity: id, now: { [unowned self] in now }) { [unowned self] request in
        operations.append(request.operation)
        try await duringJob()
        if let fail { throw fail }
        switch request.operation {
        case .check: return Data()
        case .export: return encrypted
        case .restore:
            let key = try self.key(2)
            return key.rawRepresentation + (badKey ? Data(count: 32) : key.publicKey.rawRepresentation)
        }
    }

    private func key(_ n: UInt8) throws -> Curve25519.Signing.PrivateKey {
        try .init(rawRepresentation: Data(repeating: n, count: 32))
    }

    private func file() throws -> URL {
        // Foundation shortens /private/var to /var, which is a symlink.
        let root = try XCTUnwrap(realpath(FileManager.default.temporaryDirectory.path, nil))
        defer { free(root) }
        let dir = URL(fileURLWithPath: String(cString: root), isDirectory: true)
            .appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false)
        addTeardownBlock { try FileManager.default.removeItem(at: dir) }
        return dir.appendingPathComponent("Noise ID backup.noiseid")
    }

    private func choose() async throws -> UUID {
        let url = try file()
        try encrypted.write(to: url)
        let token = try await recovery.chooseNoiseIdBackup(url)
        try FileManager.default.removeItem(at: url)
        return token
    }

    @discardableResult
    private func restore(_ token: UUID, confirm: (String, String) async -> Bool = { _, _ in
        XCTFail("Unnecessary consent prompt")
        return false
    }) async throws -> String {
        try await recovery.restoreNoiseId(token, passphrase: password, confirm: confirm)
    }

    private func reject<T>(_ expected: BackupError? = nil, _ operation: () async throws -> T,
                           file: StaticString = #filePath, line: UInt = #line) async {
        do {
            _ = try await operation()
            XCTFail("Expected failure", file: file, line: line)
        } catch {
            if let expected { XCTAssertEqual(error as? BackupError, expected, file: file, line: line) }
        }
    }

    func testExactPassphraseBytesScalarsAndSize() throws {
        for text in ["", "            ", String(repeating: "🦊", count: 11), String(repeating: "a", count: 1025)] {
            XCTAssertThrowsError(try IdentityRecovery.validate(text, confirmation: text))
        }
        let max = String(repeating: "🦊", count: 256)
        try IdentityRecovery.validate(max, confirmation: max)
        XCTAssertThrowsError(try IdentityRecovery.validate(password + "é", confirmation: password + "e\u{301}")) {
            XCTAssertEqual($0 as? BackupError, .mismatch)
        }
    }

    func testBackupOnlyIfExistingReadableAndPrivate() async throws {
        let url = try file()
        await reject(.noIdentity) { try await self.recovery.backupNoiseId(to: url, passphrase: self.password) }
        memory.unreadable = true
        await reject { try await self.recovery.backupNoiseId(to: url, passphrase: self.password) }
        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
        XCTAssertTrue(operations.isEmpty)
        memory.unreadable = false
        try memory.seed()
        try await recovery.backupNoiseId(to: url, passphrase: password)
        XCTAssertEqual(operations, [.export])
        let attrs = try FileManager.default.attributesOfItem(atPath: url.path)
        XCTAssertEqual(attrs[.posixPermissions] as? Int, 0o600)
        XCTAssertEqual(try Data(contentsOf: url), encrypted)
        XCTAssertEqual(memory.writes, 0)
    }

    func testAtomicWriteDoesNotClobberRacingOrCancelledDestination() async throws {
        let url = try file()
        let absent = try BackupFile.Destination(url)
        let old = Data("old bytes".utf8)
        try old.write(to: url)
        await reject(.saveFailed) { try await absent.write(self.encrypted, current: { true }) }
        let stale = try BackupFile.Destination(url)
        let handle = try FileHandle(forWritingTo: url)
        try handle.write(contentsOf: Data("new".utf8))
        try handle.close()
        await reject(.saveFailed) { try await stale.write(self.encrypted, current: { true }) }
        try old.write(to: url)
        let target = try BackupFile.Destination(url)
        await reject { try await target.write(self.encrypted, current: { false }) }
        XCTAssertEqual(try Data(contentsOf: url), old)
        try await target.write(encrypted, current: { true })
        XCTAssertEqual(try Data(contentsOf: url), encrypted)
        await reject(.saveFailed) { try await target.write(old, current: { true }) }
        let entries = try FileManager.default.contentsOfDirectory(atPath: url.deletingLastPathComponent().path)
        XCTAssertEqual(entries, [url.lastPathComponent])
    }

    func testRejectDirectorySymlinksAndOversizedFileBeforeHelper() async throws {
        let url = try file(), link = url.appendingPathExtension("link")
        try Data(count: 4097).write(to: url)
        await reject(.invalidFile) { try await BackupFile.read(url) }
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: url)
        await reject(.invalidFile) { try await self.recovery.chooseNoiseIdBackup(url) }
        try encrypted.write(to: url)
        for invalid in [link, url.deletingLastPathComponent()] {
            XCTAssertThrowsError(try BackupFile.Destination(invalid))
            await reject(.invalidFile) { try await self.recovery.chooseNoiseIdBackup(invalid) }
        }
        XCTAssertTrue(operations.isEmpty)
    }

    func testRestoreWithoutIdentityAndSameIdentityPreservesRevisionAndLinks() async throws {
        let token = try await choose()
        let fp = try await restore(token)
        XCTAssertEqual(fp, IdentityWire.fingerprint(try key(2).publicKey.rawRepresentation))
        XCTAssertEqual(memory.writes, 1)
        await reject(.expired) { try await self.restore(token) }
        var record = try XCTUnwrap(memory.record())
        record.links["one"] = .init(pin: Data(count: 32), member: 1)
        memory.bytes = try PropertyListEncoder().encode(record)
        let before = memory.bytes
        let again = try await restore(choose())
        XCTAssertEqual(fp, again)
        XCTAssertTrue(before == memory.bytes)
        XCTAssertEqual(memory.writes, 1)
    }

    func testRestoreStillReportsSuccessWhenSheetClosesDuringWrite() async throws {
        var old = try IdentityRecord(key: key(1))
        old.links["one"] = .init(pin: Data(count: 32), member: 1)
        memory.bytes = try PropertyListEncoder().encode(old)
        memory.afterSave = { [unowned self] in
            DispatchQueue.main.sync { self.recovery.cancelNoiseIdRestore() }
        }
        let fingerprint = try await restore(choose()) { _, _ in true }
        XCTAssertEqual(memory.accessLog, [.interactive, .interactive, .interactive])
        XCTAssertEqual(fingerprint, IdentityWire.fingerprint(try key(2).publicKey.rawRepresentation))
        XCTAssertEqual(try memory.record()?.links.count, 0)
        let status = try await id.getLocalIdentity()
        XCTAssertEqual(status["fingerprint"] as? String, fingerprint)
        id.acknowledgedRestore("another")
        XCTAssertEqual(id.restoredFingerprint, fingerprint)
        id.acknowledgedRestore(fingerprint)
        XCTAssertNil(id.restoredFingerprint)
    }

    func testDifferentIdentityRequiresExactConfirmationAndKeepsReplayHistory() async throws {
        var record = try IdentityRecord(key: key(1))
        record.links["one"] = .init(pin: Data(count: 32), member: 1)
        record.routes = [.init(pair: Data(count: 32), pin: Data(count: 32), channel: 1, epoch: 5)]
        record.challenges["one"] = [.init(nonce: Data(count: 32), issued: 4)]
        memory.bytes = try PropertyListEncoder().encode(record)
        let before = memory.bytes
        let token = try await choose()
        await reject { try await self.restore(token) { _, _ in false } }
        XCTAssertTrue(memory.bytes == before)
        XCTAssertEqual(memory.writes, 0)
        let incoming = IdentityWire.fingerprint(try key(2).publicKey.rawRepresentation)
        var prompted = false
        try await restore(choose()) { from, to in
            prompted = true
            XCTAssertEqual(from, IdentityWire.fingerprint(record.publicKey))
            XCTAssertEqual(to, incoming)
            return true
        }
        XCTAssertTrue(prompted)
        let installed = try XCTUnwrap(memory.record())
        XCTAssertEqual(IdentityWire.fingerprint(installed.publicKey), incoming)
        XCTAssertTrue(installed.links.isEmpty)
        XCTAssertEqual(installed.routes, record.routes)
        XCTAssertEqual(installed.challenges["one"]?.first?.issued, 4)
    }

    func testUnreadableStoreAndMismatchedKeyNeverInstall() async throws {
        memory.unreadable = true
        await reject { try await self.restore(self.choose()) }
        memory.unreadable = false
        memory.bytes = Data([255])
        await reject { try await self.restore(self.choose()) }
        memory.bytes = nil
        badKey = true
        await reject(.invalidFile) { try await self.restore(self.choose()) }
        XCTAssertEqual(memory.writes, 0)
    }

    func testRecheckRevisionDuringConsentAndAtFinalSave() async throws {
        try memory.seed(1)
        let token = try await choose()
        await reject(.restoreFailed) {
            try await self.restore(token) { _, _ in
                try? self.memory.seed(3)
                return true
            }
        }
        XCTAssertEqual(memory.writes, 0)
        XCTAssertEqual(try memory.record()?.publicKey, try key(3).publicKey.rawRepresentation)
        memory.beforeSave = { [memory] in try? memory.seed(4) }
        await reject { try await self.restore(self.choose()) { _, _ in true } }
        XCTAssertEqual(try memory.record()?.publicKey, try key(4).publicKey.rawRepresentation)
    }

    func testCancelFailedPasswordLimitExpiryAndWrongToken() async throws {
        let cancelled = try await choose()
        recovery.cancelNoiseIdRestore()
        await reject(.expired) { try await self.restore(cancelled) }
        let token = try await choose()
        await reject(.expired) { try await self.restore(UUID()) }
        fail = .wrongPassphrase
        for _ in 1...9 { await reject(.wrongPassphrase) { try await self.restore(token) } }
        await reject(.expired) { try await self.restore(token) }
        fail = nil
        await reject(.expired) { try await self.restore(token) }
        let expired = try await choose()
        now += 600
        await reject(.expired) { try await self.restore(expired) }
        let interrupted = try await choose()
        duringJob = { [unowned self] in now += 600 }
        await reject(.expired) { try await self.restore(interrupted) }
        XCTAssertEqual(memory.writes, 0)
    }

    func testLockStopsInFlightHelperAndCannotCommitEvenIfItReplies() async throws {
        let token = try await choose()
        duringJob = { [unowned self] in
            recovery.cancelNoiseIdRestore()
            XCTAssertTrue(Task.isCancelled)
        }
        await reject { try await self.restore(token) }
        XCTAssertEqual(memory.writes, 0)
        try memory.seed()
        let url = try file()
        await reject { try await self.recovery.backupNoiseId(to: url, passphrase: self.password) }
        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
    }

    func testLockWhileComparingAndAtStorageBoundary() async throws {
        try memory.seed()
        await reject { try await self.restore(self.choose()) { _, _ in
            self.recovery.cancelNoiseIdRestore()
            return true
        } }
        XCTAssertEqual(memory.writes, 0)
        memory.beforeSave = { [unowned self] in
            DispatchQueue.main.sync { self.recovery.cancelNoiseIdRestore() }
        }
        await reject { try await self.restore(self.choose()) { _, _ in true } }
        XCTAssertEqual(try memory.record()?.publicKey, try key(1).publicKey.rawRepresentation)
    }
}
