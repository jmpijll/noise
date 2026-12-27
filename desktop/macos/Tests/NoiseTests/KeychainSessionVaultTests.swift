import XCTest
@testable import Noise

private final class FakeKeychain: KeychainBackend {
    var items: [String: Data] = [:]
    var down = false
    var deleteFails = false
    var accessLog = [KeychainAccess]()
    var needsPrompt = false
    var beforeRead: (() -> Void)?
    func read(_ account: String, access: KeychainAccess) throws -> Data? {
        accessLog.append(access)
        beforeRead?()
        if down || (needsPrompt && access == .automatic) { throw KeychainUnavailable() }
        return items[account]
    }
    var afterWrite: (() -> Void)?
    var beforeWrite: (() -> Void)?
    func write(_ account: String, _ data: Data, ifCurrent: () -> Bool) throws {
        beforeWrite?()
        guard ifCurrent() else { throw CancellationError() }
        if down { throw KeychainUnavailable() }
        items[account] = data
        afterWrite?()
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

    func testSilentStartupExplicitRetryAndPasswordFallback() throws {
        _ = vault().save(a, session("saved", expiresAt: now + 500))
        let original = keychain.items
        let vault = vault()
        keychain.needsPrompt = true
        keychain.accessLog = []
        XCTAssertThrowsError(try vault.load(a))
        XCTAssertEqual(field(try vault.load(a, access: .interactive), "token") as? String, "saved")
        XCTAssertThrowsError(try vault.offline(a, preparing: true))
        XCTAssertThrowsError(try vault.load(a))
        XCTAssertEqual(vault.save(a, session("password"))?.kept, false)
        XCTAssertEqual(field(try vault.load(a), "token") as? String, "password")
        XCTAssertEqual(keychain.items, original)
        XCTAssertEqual(keychain.accessLog, [.automatic, .interactive, .automatic, .automatic])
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

    func testARemovedServerCannotSaveAgain() throws {
        let vault = vault()
        // The save was waiting when the server was removed.
        try vault.remove(a, registration: 1)
        XCTAssertNil(vault.save(a, session("late"), registration: 1))
        XCTAssertNil(keychain.items[a])
        // The save finished first.
        XCTAssertEqual(vault.save(a, session("first"), registration: 2)?.kept, true)
        try vault.remove(a, registration: 2)
        XCTAssertNil(keychain.items[a])
        XCTAssertNil(vault.save(a, session("first"), registration: 2))
        // Added again: a new sign-in is kept, and the old page still cannot replace it.
        XCTAssertEqual(vault.save(a, session("new"), registration: 3)?.kept, true)
        XCTAssertNil(vault.save(a, session("late"), registration: 1))
        XCTAssertEqual(field(try vault.load(a), "token") as? String, "new")
    }

    func testRemovalAlsoForgetsTheEntryBehindALaunchOnlySignIn() throws {
        _ = vault().save(a, session("old"))
        let vault = vault()
        keychain.down = true
        XCTAssertEqual(vault.save(a, session("launch"), registration: 1)?.kept, false)
        keychain.down = false
        try vault.remove(a, registration: 1)
        XCTAssertNil(keychain.items[a])
        XCTAssertNil(try vault.load(a))
    }

    func testRemovalReportsAKeychainFailureAndNeverRestores() throws {
        let vault = vault()
        _ = vault.save(a, session("old"), registration: 1)
        keychain.deleteFails = true
        XCTAssertThrowsError(try vault.remove(a, registration: 1))
        XCTAssertNotNil(keychain.items[a])
        XCTAssertNil(try self.vault().load(a), "also not after a restart")
        XCTAssertNil(vault.save(a, session("late"), registration: 1))
    }

    func testGuestAndUpgradedGuestSessions() throws {
        let pin = String(repeating: "a", count: 64)
        let vault = vault()

        // Guest session without expiresAt (or null expiresAt) is stored and restored cleanly.
        let guest = "{\"token\":\"guest-1\",\"pin\":\"\(pin)\",\"guest\":true,\"expiresAt\":null}"
        XCTAssertEqual(vault.save(a, guest), .init(kept: true, expiresAt: nil))
        let loadedGuest = try self.vault().load(a)
        XCTAssertEqual(field(loadedGuest, "token") as? String, "guest-1")
        XCTAssertEqual(field(loadedGuest, "guest") as? Bool, true)

        // Upgrading that guest session (same token) adds a 7-day deadline and preserves account fields.
        let upgradedSame = "{\"token\":\"guest-1\",\"pin\":\"\(pin)\",\"username\":\"sam\",\"memberId\":7,\"expiresAt\":\(now + 1e12)}"
        let savedSame = vault.save(a, upgradedSame)
        XCTAssertEqual(savedSame, .init(kept: true, expiresAt: now + KeychainSessionVault.week))
        let loadedSame = try self.vault().load(a)
        XCTAssertEqual(field(loadedSame, "username") as? String, "sam")
        XCTAssertEqual((field(loadedSame, "expiresAt") as? NSNumber)?.doubleValue, now + KeychainSessionVault.week)

        // Re-saving the same token without expiresAt cannot strip the registered deadline.
        let stripped = "{\"token\":\"guest-1\",\"pin\":\"\(pin)\",\"username\":\"sam\",\"memberId\":7}"
        XCTAssertEqual(vault.save(a, stripped)?.expiresAt, now + KeychainSessionVault.week)

        // Upgrading with a rotated token gets a fresh bounded 7-day deadline.
        now += 1_000
        let upgradedRotated = "{\"token\":\"reg-2\",\"pin\":\"\(pin)\",\"username\":\"sam\",\"memberId\":7,\"expiresAt\":\(now + 500)}"
        XCTAssertEqual(vault.save(a, upgradedRotated), .init(kept: true, expiresAt: now + 500))

        // Malformed expiresAt values are rejected.
        for bad in [
            "{\"token\":\"t\",\"pin\":\"\(pin)\",\"expiresAt\":true}",
            "{\"token\":\"t\",\"pin\":\"\(pin)\",\"expiresAt\":\"soon\"}",
            "{\"token\":\"t\",\"pin\":\"\(pin)\",\"expiresAt\":0}",
            "{\"token\":\"t\",\"pin\":\"\(pin)\",\"expiresAt\":-5}",
        ] {
            XCTAssertNil(vault.save(a, bad), bad)
        }
    }
}

extension KeychainSessionVaultTests {
    func testUpgradedGuestUsesOnlyThisRegistrationAndNormalDeadline() throws {
        let call = try MacBridgeCall(body: ["method": "upgradeGuest", "payload": session("guest")])
        var action = HostUserAction()
        let origin = ServerAddress(a)!.origin
        func authorize(_ shown: ServerOrigin, locked: Bool = false) throws {
            try call.authorize(from: origin, shown: shown, voice: nil, locked: locked, userAction: &action, now: 1)
        }
        XCTAssertThrowsError(try authorize(ServerAddress(b)!.origin))
        XCTAssertThrowsError(try authorize(origin, locked: true))
        try authorize(origin)
        XCTAssertThrowsError(try call.guestSession(member: nil))
        XCTAssertThrowsError(try call.guestSession(member: 8))
        let account = try call.guestSession(member: 7, now: now)
        let store = vault()
        XCTAssertEqual(store.save(a, account, registration: 3)?.expiresAt, now + KeychainSessionVault.week)
        XCTAssertEqual(field(try store.load(a), "username") as? String, "sam")
        XCTAssertNil(try store.load(b))
        try store.remove(a, registration: 3)
        XCTAssertNil(store.save(a, account, registration: 3))
        keychain.down = true
        XCTAssertEqual(store.save(a, account, registration: 4)?.kept, false)
        XCTAssertTrue(keychain.items.isEmpty)
    }
}

extension KeychainSessionVaultTests {
    func testGuestIDRequiresPositiveSafeIntegerAtSignIn() throws {
        func guest(_ raw: String) throws -> Int? {
            try MacBridgeCall(body: ["method": "signedIn", "payload": raw]).guestMemberID()
        }
        XCTAssertNil(try guest("{}"))
        XCTAssertEqual(try guest(#"{"guestMemberId":7}"#), 7)
        for value in ["true", "0", "7.5", "1e100", "9007199254740992"] {
            XCTAssertThrowsError(try guest("{\"guestMemberId\":\(value)}"))
        }
    }

    @MainActor
    func testCurrentGuestCanUpgradeWithOrWithoutStorage() async throws {
        let origin = ServerAddress(a)!.origin
        for down in [false, true] {
            let backend = FakeKeychain()
            backend.down = down
            let sessions = KeychainSessions(vault: KeychainSessionVault(backend: backend, digest: { $0 }))
            let saved = await sessions.save(origin, session("guest", expiresAt: now + 100),
                                            registration: 3, ifCurrent: { true })
            XCTAssertEqual(saved?.kept, !down)
            XCTAssertEqual(saved?.expiresAt, now + 100)
            XCTAssertEqual(backend.items.isEmpty, down)
            let remembered = try await sessions.load(origin)
            XCTAssertEqual(field(remembered, "token") as? String, "guest")
        }
    }

    @MainActor
    func testGuestWriteCompletedAfterSwitchStillCountsUntilSignOut() async throws {
        let origin = ServerAddress(a)!.origin
        let store = ServerStore(read: { nil }, write: { _ in })
        XCTAssertTrue(store.add(origin))
        let registration = try XCTUnwrap(store.registration(origin))
        let sessions = KeychainSessions(vault: vault())
        var current = true
        keychain.afterWrite = { DispatchQueue.main.sync { current = false } }
        let result = await sessions.save(origin, session("guest", expiresAt: now + 100),
                                         registration: registration, ifCurrent: { current })
        XCTAssertFalse(current)
        let saved = try XCTUnwrap(result)
        XCTAssertTrue(saved.kept)
        store.sessionSaved(origin, saved)
        XCTAssertEqual(store.server(origin.key)?.sessionExpiresAt, now + 100)
        let cleared = try await sessions.clear(origin, token: "guest")
        store.sessionCleared(origin, cleared)
        XCTAssertEqual(cleared, .saved)
        XCTAssertNil(store.server(origin.key)?.sessionExpiresAt)
        let remembered = try await sessions.load(origin)
        XCTAssertNil(remembered)
    }

    @MainActor
    func testGuestUpgradeRechecksContextInsideSlowVault() async throws {
        let start = GuestContext(visit: UUID(), document: 1, registration: 3, member: 7,
                                 shown: true, locked: false, quitting: false)
        XCTAssertTrue(start.canUpgrade)
        let changes: [(inout GuestContext) -> Void] = [
            { $0.document += 1 }, { $0.locked = true }, { $0.shown = false }, { $0.registration = nil },
            { $0.registration = 4 }, { $0.quitting = true }, { $0.member = 8 }, { $0.member = nil },
            { $0.visit = UUID() } // switched away and back
        ]
        let origin = ServerAddress(a)!.origin
        let account = session("guest", expiresAt: now + 100)
        for change in changes {
            for duringWrite in [false, true] {
                let backend = FakeKeychain()
                let sessions = KeychainSessions(vault: KeychainSessionVault(backend: backend, digest: { $0 }))
                let entered = expectation(description: "waiting for Keychain")
                let resume = DispatchSemaphore(value: 0)
                let pause = {
                    entered.fulfill()
                    XCTAssertEqual(resume.wait(timeout: .now() + 5), .success)
                }
                if duringWrite { backend.beforeWrite = pause }
                else { backend.beforeRead = pause; backend.down = true }
                var current = start
                let save = Task {
                    await sessions.save(origin, account, registration: 3, ifCurrent: { current == start })
                }
                await fulfillment(of: [entered], timeout: 5)
                change(&current)
                resume.signal()
                let result = await save.value
                XCTAssertNil(result)
                XCTAssertTrue(backend.items.isEmpty)
                backend.beforeRead = nil
                backend.down = false
                let remembered = try await sessions.load(origin)
                XCTAssertNil(remembered, "a refused upgrade must not survive in memory")
            }
        }
    }
}
