import XCTest
@testable import Noise

final class ServerTests: XCTestCase {
    private func origin(_ text: String) -> ServerOrigin { ServerAddress(text)!.origin }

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
}
