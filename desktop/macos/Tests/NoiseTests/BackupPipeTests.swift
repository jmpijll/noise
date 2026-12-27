import CryptoKit
import Security
import XCTest
@testable import Noise

final class BackupPipeTests: XCTestCase {
    private func process(_ path: String, _ arguments: [String] = [], timeout: Double = 3) async throws -> Data {
        try await BackupPipe().exchange(BackupRequest(.check, body: Data()), timeout: timeout) {
            BackupExecutable(url: URL(fileURLWithPath: path), arguments: arguments, verify: { _ in })
        }
    }

    private func pinned(_ path: String, arguments: [String] = []) throws -> BackupExecutable {
        var code: SecStaticCode?
        let url = URL(fileURLWithPath: path)
        guard SecStaticCodeCreateWithPath(url as CFURL, [], &code) == errSecSuccess, let code else {
            throw BackupError.helperFailed
        }
        return try BackupExecutable.pinned(code, arguments: arguments)
    }

    func testPinChecksRunningChildBeforeWriting() async throws {
        // The empty check request and its success reply are both three zero bytes.
        let cat = try pinned("/bin/cat")
        XCTAssertThrowsError(try cat.verify(getpid()))
        let request = try BackupRequest(.check, body: Data())
        let echo = try await process("/bin/cat")
        XCTAssertTrue(echo.isEmpty)
        do {
            _ = try await BackupPipe().exchange(request, timeout: 3) {
                BackupExecutable(url: cat.url, arguments: [], verify: { _ in throw BackupError.helperFailed })
            }
            XCTFail("Unverified child accepted a request")
        } catch { XCTAssertEqual(error as? BackupError, .helperFailed) }
    }

    func testCutOffOversizedAndCrashedReplies() async throws {
        for command in [#"printf '\000\000'"#, #"printf '\000\000\000x'"#, "exec /usr/bin/yes",
                        #"printf '\000\000\000'; exit 2"#, #"printf '\000\000\000'; kill -KILL $$"#] {
            do {
                _ = try await process("/bin/sh", ["-c", "/bin/cat >/dev/null; " + command])
                XCTFail("Malformed helper reply accepted")
            } catch { XCTAssertEqual(error as? BackupError, .helperFailed) }
        }
    }

    func testStrictLengthStatusAndOperation() throws {
        for bytes: [UInt8] in [[], [0], [1, 0], [0, 0, 64], [0, 0, 0, 1], [1, 0, 1, 0],
                               [99, 0, 0], [0, 0, 0], [0, 0, 63] + [UInt8](repeating: 0, count: 63)] {
            XCTAssertThrowsError(try bytes.withUnsafeBytes { try BackupRequest.decode($0, for: .restore) })
        }
        XCTAssertThrowsError(try BackupRequest(.check, body: Data(count: 4097)))
        XCTAssertThrowsError(try BackupRequest(.restore, passphrase: String(repeating: "a", count: 1025), body: Data()))
    }

    func testDeadlineAndCancellationStopBlockedChild() async throws {
        let start = Date()
        do {
            _ = try await process("/bin/sleep", ["8"], timeout: 0.1)
            XCTFail("Expected timeout")
        } catch { XCTAssertEqual(error as? BackupError, .helperFailed) }
        let job = Task { try await process("/bin/sleep", ["8"], timeout: 10) }
        try await Task.sleep(for: .milliseconds(100))
        job.cancel()
        do { _ = try await job.value; XCTFail("Expected cancellation") }
        catch { XCTAssertEqual(error as? BackupError, .helperFailed) }
        XCTAssertLessThan(Date().timeIntervalSince(start), 4)
    }

    /// The optional isolated rustc fixture contains only backup::run and
    /// the shared Windows codec. Neither the app nor the publisher is run.
    @MainActor
    func testWindowsFileThroughSignedPipe() async throws {
        guard let path = ProcessInfo.processInfo.environment["NOISE_ID_TEST_HELPER"] else {
            throw XCTSkip("Set NOISE_ID_TEST_HELPER to the isolated Rust backup fixture")
        }
        let executable = try pinned(path, arguments: ["--noise-id"])
        let pass = "synthetic example 🗝️ words"
        func send(_ op: BackupRequest.Operation, _ password: String, _ data: Data) async throws -> Data {
            let request = try BackupRequest(op, passphrase: password, body: data)
            return try await BackupPipe().exchange(request, timeout: 30) { executable }
        }
        // Generated with the Windows encrypt_backup and a throwaway ring key.
        let file = try IdentityWire.decode(
            "Tk9JU0VJRAAAAQEBAAEAAAAAAAMAAAABB3GQ34k06KKOTjw6a3qkFNGXn6YQivn3CBQstAAAAKdYoKcUgyOerGBSgHVsxCXUHw5AlDipXQvEe4RoRd7CLxJ4vUsVCrc_FP1-XssXnFw1cAeiStPZFafA5m9s-RbCCvD5-vBZbzchwdcwejAVZQKBiSIeHZbRAckV0-KtdGgXZerccMVY35suSEIHacVtYTd93fyGhjCykgkUo_qyifkUVQpxQMp-N8a9iaXNjQR99ugJktvpiDvNZ60fNTOTwekxXFG92w",
            length: 223)
        _ = try await send(.check, "", file)
        var keys = try await send(.restore, pass, file)
        defer { keys.resetBytes(in: keys.indices) }
        let signing = try Curve25519.Signing.PrivateKey(rawRepresentation: keys.prefix(32))
        XCTAssertEqual(signing.publicKey.rawRepresentation, keys.suffix(32))
        XCTAssertEqual(IdentityWire.fingerprint(signing.publicKey.rawRepresentation),
                       "bdf600447ed098629a700cb9afd4feff3fdbf963d4e099d2d47273cbbd7a5d12")
        let memory = IdentityMemory()
        let identity = NoiseIdentity(vault: IdentityVault(backend: memory))
        let recovery = IdentityRecovery(identity: identity, send: { request in
            try await BackupPipe().exchange(request, timeout: 30) { executable }
        })
        let root = try XCTUnwrap(realpath(FileManager.default.temporaryDirectory.path, nil))
        defer { free(root) }
        let dir = URL(fileURLWithPath: String(cString: root), isDirectory: true).appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: dir) }
        let source = dir.appendingPathComponent("windows.noiseid"), target = dir.appendingPathComponent("mac.noiseid")
        try file.write(to: source)
        let token = try await recovery.chooseNoiseIdBackup(source)
        let fingerprint = try await recovery.restoreNoiseId(token, passphrase: pass) { _, _ in
            XCTFail("No existing ID")
            return false
        }
        XCTAssertEqual(fingerprint, IdentityWire.fingerprint(signing.publicKey.rawRepresentation))
        try await recovery.backupNoiseId(to: target, passphrase: pass)
        let mac = try Data(contentsOf: target)
        XCTAssertNotEqual(file, mac)
        var restored = try await send(.restore, pass, mac)
        defer { restored.resetBytes(in: restored.indices) }
        XCTAssertTrue(keys == restored)
        var broken = file
        broken[100] ^= 1
        for (phrase, bytes) in [("wrong", file), (pass, broken)] {
            do { _ = try await send(.restore, phrase, bytes); XCTFail("Unexpected key") }
            catch { XCTAssertEqual(error as? BackupError, .wrongPassphrase) }
        }
        broken[12..<16] = Data(repeating: 255, count: 4)
        do { _ = try await send(.check, "", broken); XCTFail("Unbounded KDF") }
        catch { XCTAssertEqual(error as? BackupError, .invalidFile) }
    }
}
