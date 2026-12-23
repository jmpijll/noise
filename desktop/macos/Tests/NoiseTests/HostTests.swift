import XCTest
@testable import Noise

final class HostTests: XCTestCase {
    private let origin = ServerAddress("a.example")!.origin
    private let other = ServerAddress("b.example")!.origin

    private func decide(_ url: String, _ target: HostNavigation.Target = .main, download: Bool = false, user: Bool = true) -> HostNavigation {
        HostNavigation.decide(URL(string: url), origin: origin, target: target, download: download, userAction: user, saved: { $0 == self.other })
    }

    func testTheMainFrameStaysOnItsServer() {
        XCTAssertEqual(decide("https://a.example/client/"), .allow)
        XCTAssertEqual(decide("https://a.example.evil.test/", user: false), .cancel)
        XCTAssertEqual(decide("https://site.example/x"), .browser(URL(string: "https://site.example/x")!))
        XCTAssertEqual(decide("http://a.example/"), .browser(URL(string: "http://a.example/")!))
        for url in ["file:///etc/passwd", "javascript:alert(1)", "about:blank", "data:text/html,x", "x-apple.systempreferences:x"] {
            XCTAssertEqual(decide(url), .cancel, url)
        }
        XCTAssertEqual(decide("https://b.example/client/", .new), .server(ServerAddress("b.example")!))
        XCTAssertEqual(decide("file:///etc/passwd", .sub), .cancel)
    }

    func testDownloads() {
        XCTAssertEqual(decide("blob:https://a.example/1-2", download: true, user: false), .download)
        XCTAssertEqual(decide("blob:https://b.example/1-2", download: true), .cancel)
        XCTAssertEqual(decide("https://b.example/x.zip", download: true), .cancel)
    }

    func testAUserActionCountsOnceForItsServer() {
        var action = HostUserAction()
        XCTAssertFalse(action.use(origin, now: 1))
        action.record(origin, at: 10)
        XCTAssertFalse(action.use(other, now: 11))
        XCTAssertFalse(action.isRecent(origin, now: 16))
        XCTAssertTrue(action.use(origin, now: 11))
        XCTAssertFalse(action.use(origin, now: 11))
    }

    func testCloseNoticeSaysTheRealMicState() {
        var call = HostCallState()
        call.connected = true
        call.room = "Lounge"
        call.live = true
        XCTAssertEqual(HostCloseNotice(call: call, share: nil).text, "Your mic is on. People in Lounge can still hear you.")
        XCTAssertEqual(HostCloseNotice(call: call, share: nil).toggle, "Mute")
        call.live = false
        call.muted = true
        let notice = HostCloseNotice(call: call, share: HostShareState(title: "x"))
        XCTAssertEqual(notice.text, "Your mic is muted. Open Noise from the menu bar. Your screen share continues.")
        XCTAssertEqual(notice.toggle, "Unmute")

        // Listen only never offers a toggle button on window close.
        var listenOnly = HostCallState()
        listenOnly.connected = true
        listenOnly.room = "Lounge"
        listenOnly.listening = true
        listenOnly.canToggle = true
        let listenNotice = HostCloseNotice(call: listenOnly, share: nil)
        XCTAssertEqual(listenNotice.text, "You’re listening only. Open Noise from the menu bar.")
        XCTAssertNil(listenNotice.toggle)
    }

    func testCapturePolicyBlocksInstallingLockedAndListenOnlyGuards() {
        var listeningCall = HostCallState()
        listeningCall.connected = true
        listeningCall.listening = true
        listeningCall.canToggle = true

        var liveCall = HostCallState()
        liveCall.connected = true
        liveCall.live = true

        // 1. Update installation blocks microphone capture on shown, voice, and reconnect pages (W179).
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: true, locked: false,
            shown: origin, voice: nil, call: .idle, lastCall: nil, micActivation: nil, now: 100
        ))
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: true, locked: false,
            shown: other, voice: nil, call: .idle, lastCall: (origin, 95), micActivation: nil, now: 100
        ))

        // 2. Locked Mac denies new capture even for the active voice or Listen-only server (W192).
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: true,
            shown: origin, voice: origin, call: listeningCall, lastCall: nil, micActivation: (origin, 99), now: 100
        ))
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: true,
            shown: origin, voice: origin, call: liveCall, lastCall: nil, micActivation: nil, now: 100
        ))

        // 3. Listen-only in background cannot capture silently, but explicit hotkey/menu activation works within 5s (V22/V28/W181).
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: other, voice: origin, call: listeningCall, lastCall: nil, micActivation: nil, now: 100
        ))
        XCTAssertTrue(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: other, voice: origin, call: listeningCall, lastCall: nil, micActivation: (origin, 97), now: 100
        ))
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: other, voice: origin, call: listeningCall, lastCall: nil, micActivation: (origin, 90), now: 100
        ))

        // 4. Listen-only while shown allows explicit Turn-on-mic unless deafened or moderator-muted (V20/V25/V26).
        XCTAssertTrue(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: origin, voice: origin, call: listeningCall, lastCall: nil, micActivation: nil, now: 100
        ))
        var deafListening = listeningCall
        deafListening.deafened = true
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: origin, voice: origin, call: deafListening, lastCall: nil, micActivation: (origin, 99), now: 100
        ))
        var modMutedListening = listeningCall
        modMutedListening.canToggle = false
        var activating = modMutedListening
        activating.activating = true
        XCTAssertTrue(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: nil, voice: origin, call: activating, lastCall: nil, micActivation: (origin, 99),
            requestedAt: 100, now: 145
        ))
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: nil, voice: origin, call: activating, lastCall: nil, micActivation: (origin, 99),
            requestedAt: 120, now: 145
        ))
        XCTAssertFalse(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: origin, voice: origin, call: modMutedListening, lastCall: nil, micActivation: (origin, 99), now: 100
        ))

        // 5. Dropped Listen-only call never receives background mic reconnect grace window.
        XCTAssertFalse(HostCapturePolicy.shouldRecordReconnect(previousCall: listeningCall, nextConnected: false, wasVoiceOwner: true))
        XCTAssertTrue(HostCapturePolicy.shouldRecordReconnect(previousCall: liveCall, nextConnected: false, wasVoiceOwner: true))
        XCTAssertTrue(HostCapturePolicy.mayCapture(
            origin: origin, quitting: false, installing: false, locked: false,
            shown: other, voice: nil, call: .idle, lastCall: (origin, 50), micActivation: nil, now: 100
        ))
    }
}
