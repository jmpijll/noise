import CryptoKit
import XCTest
@testable import Noise

private final class OfflineKeychain: KeychainBackend {
    var values = [String: Data]()
    var unavailable = false
    var failDelete = false
    func read(_ account: String, access: KeychainAccess) throws -> Data? {
        if unavailable { throw KeychainUnavailable() }
        return values[account]
    }
    func write(_ account: String, _ data: Data, ifCurrent: () -> Bool) throws {
        if unavailable || !ifCurrent() { throw KeychainUnavailable() }
        values[account] = data
    }
    func delete(_ account: String) throws {
        if failDelete { throw KeychainUnavailable() }
        values[account] = nil
    }
}

@MainActor
final class OfflineStorageTests: XCTestCase {
    let a = OfflineFixture.origin, b = OfflineFixture.other
    let session = OfflineFixture.session
    private lazy var files = OfflineFixture.directory(self)
    private var rejection: OfflineError?
    private var live: OfflineSession? = OfflineFixture.session
    private var reads = 0
    private var beforeRead: (Int) -> Void = { _ in }
    private var attempts = 0
    private var afterDownload: () -> Void = {}
    private lazy var clients = OfflineClients(files: files, credentials: { [unowned self] _, _ in
        self.reads += 1
        self.beforeRead(self.reads)
        return self.live
    }, download: { [unowned self] _, _ in
        self.attempts += 1
        if let rejection = self.rejection { throw rejection }
        self.afterDownload()
        return OfflineFixture.shell()
    })

    private func ready(_ origin: ServerOrigin, _ expected: Bool, file: StaticString = #filePath, line: UInt = #line) async {
        let doc = await clients.document(origin)
        XCTAssertEqual(doc != nil, expected, file: file, line: line)
    }

    private func json(_ pin: String, _ token: String = "test") -> String {
        #"{"pin":"\#(pin)","token":"\#(token)","expiresAt":4000000000000,"_noiseOfflineKey":"spoof"}"#
    }

    func testNativeKeyNeverCrossesBridgeAndDoesNotFollowAnotherPin() async throws {
        let store = OfflineKeychain()
        let vault = KeychainSessionVault(backend: store, digest: { $0 })
        XCTAssertTrue(vault.save(a.key, json(session.pin))?.kept == true)
        let first = try XCTUnwrap(vault.offline(a.key, preparing: false))
        XCTAssertEqual(first.key.bitCount, 256)
        XCTAssertFalse(try XCTUnwrap(vault.load(a.key)).contains("_noiseOfflineKey"))
        XCTAssertTrue(vault.save(a.key, json(session.pin, "renewed"))?.kept == true)
        let renewed = try XCTUnwrap(vault.offline(a.key, preparing: true))
        XCTAssertEqual(first.key, renewed.key)
        XCTAssertTrue(vault.save(a.key, json(String(repeating: "b", count: 64)))?.kept == true)
        let changed = try XCTUnwrap(vault.offline(a.key, preparing: false))
        XCTAssertNotEqual(changed.key, first.key)
        store.failDelete = true
        XCTAssertThrowsError(try vault.clear(a.key, token: nil))
        XCTAssertNil(try vault.offline(a.key, preparing: true))
    }

    func testExistingCredentialLaunchOnlyAndExpiry() async throws {
        var time = 10.0
        let store = OfflineKeychain()
        let vault = KeychainSessionVault(backend: store, digest: { $0 }, now: { time })
        let old = Data(#"{"token":"test","pin":"\#(session.pin)","expiresAt":100}"#.utf8)
        store.values[a.key] = old
        XCTAssertNil(try vault.offline(a.key, preparing: false))
        XCTAssertEqual(store.values[a.key], old)
        let existing = try XCTUnwrap(vault.offline(a.key, preparing: true))
        XCTAssertEqual(existing.expires, 100)
        XCTAssertEqual(try vault.offline(a.key, preparing: false)?.key, existing.key)
        time = 100
        XCTAssertNil(try vault.offline(a.key, preparing: true))
        time = 20
        store.unavailable = true
        XCTAssertThrowsError(try vault.offline(a.key, preparing: false))
        XCTAssertEqual(vault.save(a.key, json(session.pin))?.kept, false)
        store.unavailable = false
        XCTAssertNil(try vault.offline(a.key, preparing: true))
    }

    func testSeparateServersAndOriginBoundCiphertext() async throws {
        await clients.prepare(a)?.value
        await clients.prepare(b)?.value
        await ready(a, true)
        await ready(b, true)
        let first = try Data(contentsOf: files.file(a))
        let second = try Data(contentsOf: files.file(b))
        XCTAssertNotEqual(first, second)
        for text in [session.pin, session.token, "app.mjs", "synthetic", "<html>"] {
            XCTAssertNil(first.range(of: Data(text.utf8)))
        }
        let attrs = try FileManager.default.attributesOfItem(atPath: files.file(a).path)
        XCTAssertEqual(attrs[.posixPermissions] as? Int, 0o600)
        try first.write(to: files.file(b))
        await ready(b, false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(b).path))
        await ready(a, true)
        // Replacing the prefix must not make a copied object valid.
        try (second.prefix(32) + first.dropFirst(32)).write(to: files.file(b))
        await ready(b, false)
        await clients.prepare(b)?.value
        clients.clear(a)
        await ready(a, false)
        await ready(b, true)
    }

    func testDamageAndTruncationFailClosed() async throws {
        await clients.prepare(a)?.value
        let bytes = try Data(contentsOf: files.file(a))
        var flipped = bytes
        flipped[flipped.count / 2] ^= 128
        for bad in [flipped, Data(bytes.dropLast()), Data(), bytes + Data([1])] {
            try bad.write(to: files.file(a))
            await ready(a, false)
        }
    }

    func testPartialBatchPreservesLastGoodButRefusalDeletesIt() async throws {
        await clients.prepare(a)?.value
        let before = try Data(contentsOf: files.file(a))
        rejection = .invalid
        await clients.prepare(a)?.value
        XCTAssertEqual(try Data(contentsOf: files.file(a)), before)
        await ready(a, true)
        rejection = .refused
        await clients.prepare(a)?.value
        await ready(a, false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
    }

    func testNewPinRemovesOldCopyBeforeFailedRefresh() async {
        await clients.prepare(a)?.value
        live = OfflineSession(token: session.token, pin: String(repeating: "b", count: 64),
                              expires: session.expires, key: session.key)
        rejection = .invalid
        await clients.prepare(a)?.value
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        await ready(a, false)
    }

    func testPinChangeOrExpiryAtPublicationAlsoRemovesPreviousVersion() async {
        for replacement in [OfflineSession(token: session.token, pin: String(repeating: "b", count: 64),
                                          expires: session.expires, key: session.key),
                            OfflineSession(token: session.token, pin: session.pin, expires: 1, key: session.key)] {
            live = session
            beforeRead = { _ in }
            await clients.prepare(a)?.value
            XCTAssertTrue(FileManager.default.fileExists(atPath: files.file(a).path))
            reads = 0
            beforeRead = { [unowned self] n in if n == 2 { live = replacement } }
            await clients.prepare(a)?.value
            XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        }
    }

    func testCredentialIsCheckedAgainAfterReadingAndBeforePublication() async {
        beforeRead = { [unowned self] n in if n == 2 { live = nil } }
        await clients.prepare(a)?.value
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        live = session
        await clients.prepare(a)?.value
        await ready(a, true)
        reads = 0
        beforeRead = { [unowned self] n in
            if n == 2 {
                live = OfflineSession(token: session.token, pin: String(repeating: "b", count: 64),
                                      expires: session.expires, key: session.key)
            }
        }
        await ready(a, false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
    }

    func testSignOutDuringDownloadAndAtFinalKeychainRead() async throws {
        afterDownload = { [unowned self] in clients.clear(a) }
        await clients.prepare(a)?.value
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        afterDownload = {}
        reads = 0
        beforeRead = { [unowned self] n in if n == 2 { clients.clear(a) } }
        await clients.prepare(a)?.value
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: files.directory.path).isEmpty)
        beforeRead = { _ in }
        await clients.prepare(a)?.value
        await ready(a, true)
        clients.expire(a)
        await ready(a, false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
    }

    func testSavedSessionInvalidatesIneligibleOrChangedPinAtOnce() async {
        for saved in [KeychainSessionVault.Saved(kept: false, expiresAt: session.expires),
                      .init(kept: true, expiresAt: 1), .init(kept: true, expiresAt: nil)] {
            await clients.prepare(a)?.value
            clients.sessionSaved(a, saved: saved, json: json(session.pin))
            XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        }
        await clients.prepare(a)?.value
        clients.sessionSaved(a, saved: .init(kept: true, expiresAt: session.expires), json: json(String(repeating: "b", count: 64)))
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        clients.stopAll()
    }

    func testExpiryAndRemovalInvalidateAnOutstandingRead() async {
        await clients.prepare(a)?.value
        reads = 0
        beforeRead = { [unowned self] n in if n == 2 { clients.clear(a) } }
        await ready(a, false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
        beforeRead = { _ in }
        await clients.prepare(a)?.value
        live = OfflineSession(token: session.token, pin: session.pin, expires: 1, key: session.key)
        await ready(a, false)
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.file(a).path))
    }

    func testHintIsOnlyAThrottledRefreshAndHTTPIsNeverCached() async throws {
        let http = try XCTUnwrap(ServerAddress("http://127.0.0.1:8080")?.origin)
        XCTAssertNil(clients.prepare(http))
        XCTAssertNil(clients.prepare(a, build: "not-a-build"))
        await clients.prepare(a, build: "0123456789abcdef")?.value
        XCTAssertEqual(attempts, 1)
        XCTAssertNil(clients.prepare(a, build: "0123456789abcdef"))
        XCTAssertNil(clients.prepare(a, build: "1234567890abcdef"))
    }
}
