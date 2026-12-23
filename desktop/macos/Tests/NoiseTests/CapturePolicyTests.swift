import XCTest

@testable import Noise

final class CapturePolicyTests: XCTestCase {
    private func window(
        _ id: UInt32, _ frame: CGRect, alpha: Double = 1, onScreen: Bool = true
    ) -> CaptureWindowCandidate {
        CaptureWindowCandidate(
            windowID: id, processID: 10, frame: frame, alpha: alpha, isOnScreen: onScreen)
    }

    func testOutputFitsWithoutEnlarging() {
        func size(_ w: Int, _ h: Int, _ mw: Int = 1920, _ mh: Int = 1080) -> [Int] {
            let size = CapturePolicy.outputSize(
                sourceWidth: w, sourceHeight: h, maxWidth: mw, maxHeight: mh)
            return [size.width, size.height]
        }
        XCTAssertEqual(size(3840, 2160), [1920, 1080])
        XCTAssertEqual(size(1281, 721), [1280, 720])
        XCTAssertEqual(size(1000, 2000), [540, 1080])
        XCTAssertEqual(size(6016, 3384, 9000, 9000), [4096, 2304])
        XCTAssertEqual(size(0, 0), [64, 64])
    }

    func testOnlyANearbySpaceChangeExplainsALostWindow() {
        XCTAssertTrue(CapturePolicy.isSpaceChange(offScreenAt: 10, spaceChanges: [9.8]))
        XCTAssertTrue(CapturePolicy.isSpaceChange(offScreenAt: 10, spaceChanges: [10.4]))
        XCTAssertFalse(CapturePolicy.isSpaceChange(offScreenAt: 10, spaceChanges: [9, 10.6]))
        XCTAssertFalse(CapturePolicy.isSpaceChange(offScreenAt: 10, spaceChanges: []))
    }

    func testWindowMatchRefusesToGuess() {
        let frame = CGRect(x: 20, y: 40, width: 800, height: 600)
        let one = window(1, frame)
        XCTAssertEqual(CapturePolicy.match(contentRect: frame, candidates: [one]), one)
        XCTAssertNil(CapturePolicy.match(contentRect: frame, candidates: [one, window(2, frame)]))
        XCTAssertNil(CapturePolicy.match(contentRect: frame, candidates: []))
        // A background tab shares the frame but is not on screen.
        XCTAssertEqual(
            CapturePolicy.match(
                contentRect: frame, candidates: [window(2, frame, onScreen: false), one]), one)
        XCTAssertNil(CapturePolicy.match(contentRect: frame, candidates: [window(1, frame, alpha: 0)]))
        XCTAssertNil(CapturePolicy.match(
            contentRect: frame, candidates: [window(1, frame.offsetBy(dx: 50, dy: 0))]))
    }

    func testZeroOriginMatchesOnSizeOnly() {
        let rect = CGRect(x: 0, y: 0, width: 800, height: 600)
        let moved = window(1, rect.offsetBy(dx: 300, dy: 200))
        XCTAssertEqual(CapturePolicy.match(contentRect: rect, candidates: [moved]), moved)
        XCTAssertNil(CapturePolicy.match(contentRect: rect, candidates: [moved, window(2, rect)]))
    }

    func testMissingSessionCountsAsLocked() {
        XCTAssertTrue(CapturePolicy.isLocked(session: nil))
        XCTAssertFalse(CapturePolicy.isLocked(session: [:]))
        XCTAssertTrue(CapturePolicy.isLocked(session: ["CGSSessionScreenIsLocked": NSNumber(value: true)]))
        XCTAssertTrue(CapturePolicy.isLocked(session: ["kCGSSessionOnConsoleKey": NSNumber(value: false)]))
        XCTAssertFalse(CapturePolicy.isLocked(session: ["kCGSSessionOnConsoleKey": NSNumber(value: true)]))
    }

    func testAudioNeverWidens() {
        let app = CaptureAudioApp(
            id: UUID(), name: "Game", bundleID: "test.game", bundlePath: "/Game.app", processID: 1)
        for choice in [CaptureAudioChoice.app(app), .allMac] {
            XCTAssertFalse(choice.isValid(forWindow: true))
            XCTAssertTrue(choice.isValid(forWindow: false))
        }
        XCTAssertTrue(CaptureAudioChoice.windowApp.isValid(forWindow: true))
        XCTAssertFalse(CaptureAudioChoice.windowApp.isValid(forWindow: false))
        XCTAssertTrue(CapturePolicy.isSameApp(app, bundleID: "test.game", bundlePath: "/Game.app"))
        XCTAssertFalse(CapturePolicy.isSameApp(app, bundleID: "test.game", bundlePath: "/Other.app"))
        XCTAssertFalse(CapturePolicy.isSameApp(app, bundleID: nil, bundlePath: "/Game.app"))
    }

    func testInternalProcessesAreNotAudioChoices() {
        func isInternal(_ id: String?) -> Bool {
            CapturePolicy.isInternalAudioProcess(bundleID: id, noiseBundleIDs: ["test.noise"])
        }
        for id in ["com.apple.WebKit.WebContent", "com.apple.WebKit.GPU", "com.apple.webkit.Networking",
                   "test.noise", "test.noise.helper"] {
            XCTAssertTrue(isInternal(id), id)
        }
        for id in ["com.apple.Safari", "com.apple.WebKitty", "test.noisemaker", nil] {
            XCTAssertFalse(isInternal(id), id ?? "nil")
        }
    }

    func testWindowMinimisedDuringReviewIsNotUsable() {
        var state = CaptureReviewVisibility()
        XCTAssertFalse(state.isUsable)
        state.observe(isOnScreen: true, isAppHidden: false, at: 1)
        XCTAssertTrue(state.isUsable)
        state.observe(isOnScreen: false, isAppHidden: false, at: 10)
        XCTAssertEqual(state.settle(now: 10.25, spaceChanges: []), 0.3, accuracy: 0.001)
        XCTAssertEqual(state.settle(now: 10.6, spaceChanges: []), 0)
        XCTAssertFalse(state.isUsable)
        // A later Space change does not make it usable. Seeing it again does.
        state.settle(now: 20, spaceChanges: [20])
        state.observe(isOnScreen: false, isAppHidden: false, at: 20)
        XCTAssertFalse(state.isUsable)
        state.observe(isOnScreen: true, isAppHidden: false, at: 21)
        XCTAssertTrue(state.isUsable)
    }

    func testSpaceChangeDuringReviewKeepsTheWindowUsable() {
        var state = CaptureReviewVisibility()
        state.observe(isOnScreen: true, isAppHidden: false, at: 1)
        state.observe(isOnScreen: false, isAppHidden: false, at: 10)
        XCTAssertEqual(state.settle(now: 10.2, spaceChanges: [10.2]), 0)
        XCTAssertTrue(state.isUsable)
        // The change may be forgotten by the time the user goes live.
        XCTAssertEqual(state.settle(now: 60, spaceChanges: []), 0)
        XCTAssertTrue(state.isUsable)
        state.observe(isOnScreen: false, isAppHidden: true, at: 61)
        XCTAssertFalse(state.isUsable)
    }

    func testRetryAndTimestamps() {
        XCTAssertEqual(CapturePolicy.hardwareRetryDelay(failures: 1), 30)
        XCTAssertEqual(CapturePolicy.hardwareRetryDelay(failures: 2), 60)
        XCTAssertEqual(CapturePolicy.hardwareRetryDelay(failures: 50), 600)
        XCTAssertEqual(CapturePolicy.nextTimestamp(5, after: nil), 5)
        XCTAssertEqual(CapturePolicy.nextTimestamp(5, after: 9), 10)
        XCTAssertEqual(CapturePolicy.nextTimestamp(12, after: 9), 12)
    }

    func testLifecycleNeedsAnExplicitStart() throws {
        var state = CaptureLifecycle()
        let first = try XCTUnwrap(state.beginStart())
        XCTAssertNil(state.beginStart())
        XCTAssertTrue(state.finishStart(first))
        XCTAssertNil(state.beginStart())
        XCTAssertTrue(state.pause(.locked))
        XCTAssertFalse(state.pause(.user))
        XCTAssertEqual(state.phase, .paused(.locked))

        let failed = try XCTUnwrap(state.beginStart())
        state.abortStart(failed)
        XCTAssertEqual(state.phase, .paused(.locked))
    }

    func testPauseAndEndCancelAStart() throws {
        var state = CaptureLifecycle()
        let starting = try XCTUnwrap(state.beginStart())
        XCTAssertFalse(state.pause(.locked))
        XCTAssertFalse(state.finishStart(starting))
        XCTAssertEqual(state.phase, .idle)

        let live = try XCTUnwrap(state.beginStart())
        XCTAssertTrue(state.finishStart(live))
        XCTAssertTrue(state.pause(.changingSource))
        let replacement = try XCTUnwrap(state.beginStart())
        XCTAssertTrue(state.end())
        XCTAssertFalse(state.finishStart(replacement))
        XCTAssertFalse(state.end())
    }
}
