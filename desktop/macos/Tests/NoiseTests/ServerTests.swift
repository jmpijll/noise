import XCTest
@testable import Noise

final class ServerTests: XCTestCase {
    private func origin(_ text: String) -> ServerOrigin { ServerAddress(text)!.origin }

    func testSavedNameIsBoundToOneOriginAndSingleLine() {
        var disk: Data?
        let store = ServerStore(read: { disk }, write: { disk = $0 })
        let a = origin("afterhours.example"), b = origin("lan.example")
        XCTAssertTrue(store.add(a))
        XCTAssertTrue(store.add(b))
        store.setName(" \nAfter\u{202e}Hours ", for: a)
        store.setName(String(repeating: "x", count: 200), for: b)
        store.setName("A" + String(repeating: "\u{301}", count: 600), for: a)
        let reloaded = ServerStore(read: { disk }, write: { _ in })
        XCTAssertEqual(reloaded.displayName(a), "After Hours")
        XCTAssertEqual(reloaded.displayName(b).count, 80)
        reloaded.setName("\n", for: a)
        XCTAssertEqual(reloaded.displayName(a), a.host)
        reloaded.remove(b)
        reloaded.setName("LAN Club", for: b)
        XCTAssertNil(reloaded.server(b.key))
    }

    func testAddresses() {
        XCTAssertEqual(ServerAddress(" Noise.Example.org ")?.origin.key, "https://noise.example.org")
        XCTAssertEqual(ServerAddress("https://a.example:443/client/")?.origin.key, "https://a.example")
        XCTAssertEqual(ServerAddress("a.example:8443")?.origin.key, "https://a.example:8443")
        XCTAssertEqual(ServerAddress("localhost:4700")?.origin.key, "http://localhost:4700")
        XCTAssertEqual(ServerAddress("[::1]:4700")?.origin.key, "http://[::1]:4700")
        XCTAssertEqual(ServerAddress("a.example")?.page.absoluteString, "https://a.example/client/")
        for bad in ["", "http://a.example", "http://127.evil.example", "javascript:alert(1)", "file:///etc/passwd", "https://u:p@a.example",
                    "https://a.example/other", "https://a.example/?q=1", "https://a.example/#x", "a b", "https://a.example:0"] {
            XCTAssertNil(ServerAddress(bad), bad)
        }
    }

    func testInviteStaysOutOfTheOrigin() {
        let invite = String(repeating: "a", count: 64) + "." + String(repeating: "B", count: 43)
        let address = ServerAddress("https://a.example/#" + invite)
        XCTAssertEqual(address?.page.absoluteString, "https://a.example/client/#" + invite)
        XCTAssertEqual(address?.origin.key, "https://a.example")
        XCTAssertEqual(address?.invite, invite)
        XCTAssertNil(address?.clientLink)
    }

    func testVoiceRoomInvitesAndClientLinks() {
        let base = String(repeating: "a", count: 64) + "." + String(repeating: "B", count: 43)
        for room in ["1", "42", "9007199254740991"] {
            let voiceInvite = base + "~" + room
            let address = ServerAddress("https://a.example/client/#" + voiceInvite)
            XCTAssertEqual(address?.invite, voiceInvite)
            XCTAssertEqual(address?.page.absoluteString, "https://a.example/client/#" + voiceInvite)
            XCTAssertEqual(address?.origin.key, "https://a.example")
        }
        for badRoom in ["", "0", "01", "12345678901234567", "abc", "1~2", "%31"] {
            XCTAssertNil(ServerAddress("https://a.example/client/#" + base + "~" + badRoom), badRoom)
        }

        let pin = String(repeating: "a", count: 64)
        let digest = String(repeating: "f", count: 64)
        let validLinks = [
            "c=12",
            "m=12.345",
            "m=12.345.100",
            "dms",
            "dm-home=\(pin).42.\(digest)",
        ]
        for link in validLinks {
            XCTAssertNil(ServerAddress("https://a.example/client/#" + link), "requires saved server: \(link)")
            let address = ServerAddress("https://a.example/client/#" + link, allowClientLink: true)
            XCTAssertNil(address?.invite)
            XCTAssertEqual(address?.clientLink, link)
            XCTAssertEqual(address?.page.absoluteString, "https://a.example/client/#" + link)
        }
        let badLinks = [
            "c=", "c=abc", "c=12345678901234567",
            "m=12", "m=12.34.56.78", "m=12.abc",
            "dms=1", "dms/",
            "dm-home=\(pin.uppercased()).42.\(digest)",
            "dm-home=\(pin).1234567890123456.\(digest)",
            "dm-home=short.42.\(digest)",
            "c=%31",
        ]
        for bad in badLinks {
            XCTAssertNil(ServerAddress("https://a.example/client/#" + bad, allowClientLink: true), bad)
        }
    }

    func testSecurityOriginSpelling() {
        XCTAssertEqual(ServerOrigin(scheme: "https", host: "a.example", port: 0), origin("a.example"))
        XCTAssertEqual(ServerOrigin(scheme: "http", host: "::1", port: 4700), origin("[::1]:4700"))
        XCTAssertNil(ServerOrigin(scheme: "http", host: "a.example", port: 0))
        XCTAssertNil(ServerOrigin(scheme: "https", host: "", port: 0))
    }

    func testStoreKeepsServersAndLocks() {
        var disk: Data?
        let store = ServerStore(read: { disk }, write: { disk = $0 })
        let a = origin("a.example")
        XCTAssertTrue(store.add(a))
        XCTAssertTrue(store.add(a))
        store.setLast(a)
        store.sessionSaved(a, .init(kept: true, expiresAt: 2_000))
        XCTAssertFalse(store.servers[0].needsSignIn(at: Date(timeIntervalSince1970: 1)))
        XCTAssertTrue(store.servers[0].needsSignIn(at: Date(timeIntervalSince1970: 2)))
        XCTAssertEqual(store.nextExpiry(after: Date(timeIntervalSince1970: 1)), Date(timeIntervalSince1970: 2))
        store.setLocked(a, true)
        let again = ServerStore(read: { disk }, write: { _ in })
        XCTAssertEqual(again.servers, store.servers)
        XCTAssertEqual(again.last, a)
        store.setLocked(a, false)
        XCTAssertFalse(store.servers[0].needsSignIn(at: Date()))
        store.remove(a)
        XCTAssertNil(store.last)
    }

    func testAddingAServerAgainIsANewRegistration() throws {
        var disk: Data?
        let store = ServerStore(read: { disk }, write: { disk = $0 })
        let a = origin("a.example"), b = origin("b.example")
        XCTAssertNil(store.registration(a))
        _ = store.add(a)
        _ = store.add(b)
        let first = try XCTUnwrap(store.registration(a))
        XCTAssertNotEqual(store.registration(b), first)
        _ = store.add(a)
        XCTAssertEqual(store.registration(a), first, "it was never removed")
        store.remove(a)
        XCTAssertNil(store.registration(a))
        _ = store.add(a)
        XCTAssertNotNil(store.registration(a))
        XCTAssertNotEqual(store.registration(a), first)
        let again = ServerStore(read: { disk }, write: { _ in })
        XCTAssertNotNil(again.registration(a))
        XCTAssertNotEqual(again.registration(a), again.registration(b))
    }

    func testALaunchOnlySignInLeavesTheKeptLock() {
        var disk: Data?
        let store = ServerStore(read: { disk }, write: { disk = $0 })
        let a = origin("a.example"), now = Date(timeIntervalSince1970: 10)
        _ = store.add(a)
        store.sessionSaved(a, .init(kept: true, expiresAt: 2_000))
        store.sessionSaved(a, .init(kept: false, expiresAt: 20_000))
        store.setLocked(a, false)
        XCTAssertFalse(store.servers[0].needsSignIn(at: now))
        XCTAssertEqual(store.nextExpiry(after: now), Date(timeIntervalSince1970: 20))
        XCTAssertTrue(ServerStore(read: { disk }, write: { _ in }).servers[0].needsSignIn(at: now), "next launch")
        store.sessionSaved(a, .init(kept: false, expiresAt: nil))
        XCTAssertNil(store.nextExpiry(after: now))
        store.sessionCleared(a, .nothing)
        XCTAssertFalse(store.servers[0].needsSignIn(at: now))
        store.sessionCleared(a, .launch)
        XCTAssertTrue(store.servers[0].needsSignIn(at: now), "the kept sign-in is still expired")
        store.sessionSaved(a, .init(kept: false, expiresAt: 20_000))
        store.setLocked(a, true)
        XCTAssertTrue(store.servers[0].needsSignIn(at: now), "it can expire too")
    }

    func testOneCallAtATime() {
        var pages = ServerPages()
        let a = origin("a.example"), b = origin("b.example")
        _ = pages.show(a) { _ in false }
        XCTAssertNil(pages.callChanged(a, connected: true))
        _ = pages.show(b) { _ in false }
        XCTAssertEqual(pages.callChanged(b, connected: true), a, "the shown server takes the call")
        XCTAssertEqual(pages.voice, b)
        XCTAssertNil(pages.callChanged(a, connected: false))
        XCTAssertEqual(pages.voice, b, "the old call ending changes nothing")
        XCTAssertEqual(pages.callChanged(a, connected: true), a, "a hidden server cannot take it")
        XCTAssertEqual(pages.voice, b)
    }

    func testBusyServersStayOpen() {
        var pages = ServerPages()
        let all = (1...7).map { origin("s\($0).example") }
        for server in all.prefix(5) { XCTAssertEqual(pages.show(server) { _ in false }, []) }
        _ = pages.callChanged(all[0], connected: true)
        // s1 is in the background, so it was refused. Join it properly.
        _ = pages.show(all[0]) { _ in false }
        _ = pages.callChanged(all[0], connected: true)
        XCTAssertEqual(pages.show(all[5]) { $0 == all[1] }, [all[2]])
        XCTAssertEqual(pages.show(all[6]) { _ in true }, [], "nothing idle to close")
        XCTAssertEqual(pages.shown, all[6])
    }

    func testStoreSanitizesUntrustedServerNames() {
        let raw = Data("{\"servers\":[{\"origin\":\"https://a.example\",\"name\":\"Bad\\u0007\\n\\u202EName\",\"locked\":false}]}".utf8)
        let store = ServerStore(read: { raw }, write: { _ in })
        XCTAssertEqual(store.displayName(origin("a.example")), "Bad   Name")
        let blank = Data("{\"servers\":[{\"origin\":\"https://a.example\",\"name\":\"\\n\\t\",\"locked\":false}]}".utf8)
        let fallback = ServerStore(read: { blank }, write: { _ in })
        XCTAssertEqual(fallback.displayName(origin("a.example")), "a.example")
    }
}
