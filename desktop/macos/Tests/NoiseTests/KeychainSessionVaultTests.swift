import XCTest
@testable import Noise

private final class FakeKeychain: KeychainBackend {
    var items: [String: Data] = [:]
    var down = false
    var deleteFails = false
    func read(_ account: String) throws -> Data? {
        if down { throw KeychainUnavailable() }
        return items[account]
    }
    func write(_ account: String, _ data: Data) throws {
        if down { throw KeychainUnavailable() }
        items[account] = data
    }
    func delete(_ account: String) throws {
        if down || deleteFails { throw KeychainUnavailable() }
        items[account] = nil
    }
}

final class KeychainSessionVaultTests: XCTestCase {
    private let a = "https://a.example", b = "https://b.example"
    private let keychain = FakeKeychain()
    private var signedOut: [String: String] = [:]
    private var now = 1_000_000.0

    private func vault() -> KeychainSessionVault {
        KeychainSessionVault(backend: keychain, digest: { "#" + $0 }, signedOut: signedOut,
                             saveSignedOut: { self.signedOut = $0 }, now: { self.now })
    }

    private func session(_ token: String, expiresAt: Double? = nil) -> String {
        let end = expiresAt.map { ",\"createdAt\":\(now),\"expiresAt\":\($0)" } ?? ""
        return "{\"token\":\"\(token)\",\"pin\":\"\(String(repeating: "a", count: 64))\",\"username\":\"sam\",\"memberId\":7\(end)}"
    }

    private func field(_ session: String?, _ name: String) -> Any? {
        session.flatMap { (try? JSONSerialization.jsonObject(with: Data($0.utf8))) as? [String: Any] }?[name]
    }

    func testKeptPerServer() throws {
        let vault = vault()
        XCTAssertNil(vault.save(a, "{}"))
        XCTAssertNil(vault.save(a, "{\"token\":\"t\",\"pin\":\"short\"}"))
        XCTAssertEqual(vault.save(a, session("one"))?.kept, true)
        let loaded = try self.vault().load(a)
        XCTAssertEqual(field(loaded, "token") as? String, "one")
        XCTAssertEqual((field(loaded, "memberId") as? NSNumber)?.intValue, 7)
        XCTAssertNil(try self.vault().load(b))
    }

    func testDeadlineIsNeverExtended() {
        let vault = vault()
        XCTAssertEqual(vault.save(a, session("one", expiresAt: now + 100))?.expiresAt, now + 100)
        now += 50
        XCTAssertEqual(vault.save(a, session("one", expiresAt: now + 500))?.expiresAt, 1_000_100)
        XCTAssertEqual(vault.save(a, session("two", expiresAt: now + 1e12))?.expiresAt, now + KeychainSessionVault.week)
    }

    func testClearLeavesAnotherAccount() throws {
        let vault = vault()
        _ = vault.save(a, session("two"))
        XCTAssertEqual(try vault.clear(a, token: "one"), .nothing)
        XCTAssertNotNil(try vault.load(a))
        XCTAssertEqual(try vault.clear(a, token: "two"), .saved)
        XCTAssertNil(try vault.load(a))
    }

    func testOutageKeepsTheEntryAndLastsOneLaunch() throws {
        _ = vault().save(a, session("old"))
        let before = keychain.items
        let vault = vault()
        keychain.down = true
        XCTAssertThrowsError(try vault.load(a))
        XCTAssertEqual(vault.save(a, session("new"))?.kept, false)
        keychain.down = false
        XCTAssertEqual(field(try vault.load(a), "token") as? String, "new")
        XCTAssertEqual(vault.save(a, session("newer"))?.kept, false)
        XCTAssertEqual(keychain.items, before)
        XCTAssertEqual(field(try self.vault().load(a), "token") as? String, "old", "next launch")
    }

    func testRetryAfterOutage() throws {
        _ = vault().save(a, session("old"))
        let vault = vault()
        keychain.down = true
        XCTAssertThrowsError(try vault.load(a))
        keychain.down = false
        XCTAssertEqual(field(try vault.load(a), "token") as? String, "old")
        XCTAssertEqual(vault.save(a, session("new"))?.kept, true)
    }

    func testSaveDoesNotReplaceAnEntryItCannotRead() {
        _ = vault().save(a, session("old"))
        keychain.down = true
        XCTAssertEqual(vault().save(a, session("new"))?.kept, false)
        keychain.down = false
        XCTAssertEqual(field(try? vault().load(a), "token") as? String, "old")
    }

    func testSignOutDuringAnOutageLeavesTheEntryAndRecovers() throws {
        _ = vault().save(a, session("old"))
        let before = keychain.items
        let vault = vault()
        keychain.down = true
        XCTAssertThrowsError(try vault.load(a))
        _ = vault.save(a, session("new"))
        XCTAssertEqual(try vault.clear(a, token: "old"), .nothing)
        XCTAssertEqual(try vault.clear(a, token: "new"), .launch)
        XCTAssertEqual(keychain.items, before)
        XCTAssertEqual(vault.save(a, session("again"))?.kept, false, "still down")
        XCTAssertEqual(try vault.clear(a, token: "again"), .launch)
        keychain.down = false
        XCTAssertEqual(vault.save(a, session("later"))?.kept, true)
    }

    func testRemovingAServerDuringAnOutageForgetsItsSignIn() throws {
        _ = vault().save(a, session("old"))
        keychain.down = true
        XCTAssertThrowsError(try vault().clear(a, token: nil))
        keychain.down = false
        XCTAssertNil(try vault().load(a))
        XCTAssertNil(keychain.items[a])
        _ = vault().save(a, session("new"))
        XCTAssertNotNil(try vault().load(a))
    }

    func testRefusedSignOutIsNeverRestored() throws {
        _ = vault().save(a, session("old"))
        keychain.deleteFails = true
        XCTAssertThrowsError(try vault().clear(a, token: "old"))
        XCTAssertNil(try vault().load(a))
        keychain.deleteFails = false
        XCTAssertNil(try vault().load(a))
        XCTAssertNil(keychain.items[a])
        XCTAssertEqual(signedOut, [:])
    }
}
