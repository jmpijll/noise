import AppKit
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
        XCTAssertEqual(decide("https://a.example/client/#c=12", .new), .server(ServerAddress("https://a.example/client/#c=12", allowClientLink: true)!))
        XCTAssertEqual(decide("https://b.example/client/#m=12.34.10", .new), .server(ServerAddress("https://b.example/client/#m=12.34.10", allowClientLink: true)!))
        XCTAssertEqual(decide("https://b.example/client/#dms", .new), .server(ServerAddress("https://b.example/client/#dms", allowClientLink: true)!))
        let voiceInvite = String(repeating: "a", count: 64) + "." + String(repeating: "B", count: 43) + "~9"
        XCTAssertEqual(decide("https://b.example/client/#" + voiceInvite, .new), .server(ServerAddress("https://b.example/client/#" + voiceInvite)!))
        XCTAssertEqual(decide("https://unsaved.example/client/#c=12", .new), .browser(URL(string: "https://unsaved.example/client/#c=12")!))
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

    func testALinkToAnOpenServerNeverEndsItsCall() {
        let page = URL(string: "https://a.example/client/")!
        let link = URL(string: "https://a.example/client/#m=12.345")!
        func step(_ current: URL?, _ target: URL, ready: Bool = true, busy: Bool) -> HostLinkStep {
            HostLinkStep.decide(current: current, target: target, ready: ready, busy: busy)
        }
        for busy in [true, false] {
            XCTAssertEqual(step(page, link, busy: busy), .fragment("m=12.345"))
            XCTAssertEqual(step(URL(string: "https://a.example/client/#dms"), link, busy: busy), .fragment("m=12.345"))
        }
        for (current, target, ready) in [(URL(string: "https://a.example/client/?x=1"), link, true), (nil, link, true),
                                         (page, link, false), (page, page, true)] as [(URL?, URL, Bool)] {
            XCTAssertEqual(step(current, target, ready: ready, busy: true), .frontOnly)
            XCTAssertEqual(step(current, target, ready: ready, busy: false), .load)
        }
    }

    func testOnlyTheShownPagesOwnWindowCountsAsFront() {
        func front(active: Bool = true, hidden: Bool = false, key: Bool = true, noise: Bool, full: Bool) -> Bool {
            HostFront.accepts(active: active, hidden: hidden, key: key, inNoiseWindow: noise, fullScreen: full)
        }
        XCTAssertTrue(front(noise: true, full: false))
        XCTAssertTrue(front(noise: false, full: true), "WebKit's window for a full-screen stream")
        XCTAssertFalse(front(noise: false, full: false), "some other window")
        for (noise, full) in [(true, false), (false, true)] {
            XCTAssertFalse(front(active: false, noise: noise, full: full))
            XCTAssertFalse(front(hidden: true, noise: noise, full: full))
            XCTAssertFalse(front(key: false, noise: noise, full: full))
        }
    }

    @MainActor
    func testServerBarAndDockBadgeUnreadCounts() {
        let quiet = HostServerBar.Item(origin: origin, name: "alpha.example", shown: false, locked: false, inCall: false, sharing: false)
        XCTAssertEqual(quiet.buttonTitle, "AL")
        XCTAssertEqual(quiet.label, "alpha.example")

        let dot = HostServerBar.Item(origin: origin, name: "alpha.example", shown: false, locked: false, inCall: false, sharing: false, activity: HostUnread(dms: 0, unread: true))
        XCTAssertEqual(dot.buttonTitle, "AL •")
        XCTAssertEqual(dot.label, "alpha.example, unread")

        let counted = HostServerBar.Item(origin: origin, name: "alpha.example", shown: false, locked: false, inCall: true, sharing: false, activity: HostUnread(dms: 4, unread: true))
        XCTAssertEqual(counted.buttonTitle, "AL · 4")
        XCTAssertEqual(counted.label, "alpha.example, 4 unread, in voice")

        let capped = HostServerBar.Item(origin: origin, name: "alpha.example", shown: false, locked: false, inCall: false, sharing: false, activity: HostUnread(dms: 150, unread: true))
        XCTAssertEqual(capped.buttonTitle, "AL · 99+")
        XCTAssertEqual(capped.label, "alpha.example, 150 unread")

        var selected = counted
        selected.shown = true
        XCTAssertEqual(selected.buttonTitle, "AL")
        selected.activity.mentions = 1
        XCTAssertEqual(selected.buttonTitle, "AL · 1")
        XCTAssertEqual(selected.label, "alpha.example, 1 mention, in voice")
        selected.shown = false
        XCTAssertEqual(selected.buttonTitle, "AL · 5")
        var state = MenuBarController.State()
        XCTAssertFalse(state.unread)
        state.servers = [MenuServerItem(origin: origin, name: "Alpha", shown: true, hasUnread: true)]
        XCTAssertTrue(state.unread)
        XCTAssertNil(DockBadge.label(count: state.count))
        state.servers[0].unreadCount = 5
        XCTAssertEqual(DockBadge.label(count: state.count), "5")

        XCTAssertNil(DockBadge.label(count: 0))
        XCTAssertEqual(DockBadge.label(count: 1), "1")
        XCTAssertEqual(DockBadge.label(count: 99), "99")
        XCTAssertEqual(DockBadge.label(count: 100), "99+")
    }

    func testHostZoomBoundsStepsAndPersistence() {
        var zoom = HostZoom()
        XCTAssertEqual(zoom.factor, 1.0)
        XCTAssertTrue(zoom.canZoomIn)
        XCTAssertTrue(zoom.canZoomOut)
        XCTAssertFalse(zoom.canReset)

        XCTAssertTrue(zoom.zoomIn())
        XCTAssertEqual(zoom.factor, 1.1)
        XCTAssertTrue(zoom.canReset)
        while zoom.zoomIn() {}
        XCTAssertEqual(zoom.factor, 2.0)
        XCTAssertFalse(zoom.canZoomIn)
        XCTAssertFalse(zoom.zoomIn())

        XCTAssertTrue(zoom.reset())
        XCTAssertEqual(zoom.factor, 1.0)
        XCTAssertFalse(zoom.reset())

        while zoom.zoomOut() {}
        XCTAssertEqual(zoom.factor, 0.8)
        XCTAssertFalse(zoom.canZoomOut)
        XCTAssertFalse(zoom.zoomOut())

        XCTAssertEqual(HostZoom(factor: 0.2).factor, 0.8)
        XCTAssertEqual(HostZoom(factor: 4.0).factor, 2.0)
        XCTAssertEqual(HostZoom(factor: .nan).factor, 1.0)

        let suite = "noise.zoom.test.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        XCTAssertEqual(HostZoom(defaults: defaults).factor, 1.0)
        var saved = HostZoom(factor: 1.5)
        saved.save(to: defaults)
        XCTAssertEqual(HostZoom(defaults: defaults).factor, 1.5)
        saved.reset()
        saved.save(to: defaults)
        XCTAssertEqual(HostZoom(defaults: defaults).factor, 1.0)
    }

    @MainActor
    func testContextMenuKeepsSystemTextMenuAndHidesPageMenu() {
        func item(_ title: String, id: String? = nil, action: Selector? = nil) -> NSMenuItem {
            let entry = NSMenuItem(title: title, action: action, keyEquivalent: "")
            if let id { entry.identifier = NSUserInterfaceItemIdentifier(id) }
            return entry
        }

        // Page menu (Back, Reload, Inspect) outside text fields is hidden completely.
        let pageMenu = NSMenu()
        pageMenu.addItem(item("Back", id: "WKMenuItemIdentifierGoBack"))
        pageMenu.addItem(item("Reload", id: "WKMenuItemIdentifierReload"))
        pageMenu.addItem(.separator())
        pageMenu.addItem(item("Inspect Element", id: "WKMenuItemIdentifierInspectElement"))
        HostContextMenu.filter(pageMenu)
        XCTAssertTrue(pageMenu.items.isEmpty)

        // Text field menu keeps spelling suggestions, Writing Tools, Cut/Copy/Paste,
        // and strips any browser navigation or inspect items plus stray separators.
        let textMenu = NSMenu()
        textMenu.addItem(item("spelling", id: "WKMenuItemIdentifierGuessSpelling"))
        textMenu.addItem(.separator())
        textMenu.addItem(item("Writing Tools", id: "WKMenuItemIdentifierWritingTools"))
        textMenu.addItem(.separator())
        textMenu.addItem(item("Cut", id: "WKMenuItemIdentifierCut", action: #selector(NSText.cut(_:))))
        textMenu.addItem(item("Copy", id: "WKMenuItemIdentifierCopy", action: #selector(NSText.copy(_:))))
        textMenu.addItem(item("Paste", id: "WKMenuItemIdentifierPaste", action: #selector(NSText.paste(_:))))
        textMenu.addItem(.separator())
        textMenu.addItem(item("Reload", id: "WKMenuItemIdentifierReload"))
        textMenu.addItem(item("Inspect Element", id: "WKMenuItemIdentifierInspectElement"))
        HostContextMenu.filter(textMenu)
        XCTAssertEqual(
            textMenu.items.map { $0.isSeparatorItem ? "-" : $0.title },
            ["spelling", "-", "Writing Tools", "-", "Cut", "Copy", "Paste"]
        )

        // WebKit offers Writing Tools for selected plain text too, but never Paste.
        let selection = NSMenu()
        selection.addItem(item("Look Up", id: "WKMenuItemIdentifierLookUp"))
        selection.addItem(item("Copy", id: "WKMenuItemIdentifierCopy", action: #selector(NSText.copy(_:))))
        selection.addItem(item("Writing Tools", id: "WKMenuItemIdentifierWritingTools"))
        HostContextMenu.filter(selection)
        XCTAssertTrue(selection.items.isEmpty)
    }
}

extension HostTests {
    @MainActor
    func testRemovedShownPageCannotStealVoice() {
        var pages = ServerPages()
        _ = pages.show(other) { _ in false }
        _ = pages.callChanged(other, connected: true)
        _ = pages.show(origin) { _ in false }
        var joined = HostCallState()
        joined.connected = true
        var leaves = 0
        func report(_ call: HostCallState, registered: Bool) {
            HostCoordinator.reportCall(call, registered: registered, update: {
                _ = pages.callChanged(origin, connected: $0.connected)
            }, leave: { leaves += 1 }, disconnected: {
                if pages.voice == origin { _ = pages.callChanged(origin, connected: false) }
            })
        }
        report(joined, registered: false)
        XCTAssertEqual(pages.voice, other)
        XCTAssertEqual(leaves, 1)
        report(.idle, registered: false)
        XCTAssertEqual(pages.voice, other)
        report(joined, registered: true)
        XCTAssertEqual(pages.voice, origin)
        report(.idle, registered: false)
        XCTAssertNil(pages.voice)
    }

    @MainActor
    func testSessionReadCannotOutliveRegistration() async throws {
        var registration: Int? = 1
        let result = try await HostCoordinator.loadSession(current: { registration == 1 }) {
            await Task.yield()
            registration = 2
            return "old"
        }
        XCTAssertNil(result)
        let removed = try await HostCoordinator.loadSession(current: { registration == 1 }) {
            XCTFail("Already removed")
            return "new"
        }
        XCTAssertNil(removed)
        let live = try await HostCoordinator.loadSession(current: { registration == 2 }) { "new" }
        XCTAssertEqual(live, "new")
    }
}
