import XCTest
@testable import Noise

final class LifecycleStateTests: XCTestCase {
    func testLockAloneIsNotSleep() {
        var state = LifecycleState()
        XCTAssertEqual(state.screenLocked(), [.lock])
        XCTAssertEqual(state.screenLocked(), [])
        XCTAssertEqual(state.screenUnlocked(), [.unlock])
    }

    func testWakeWaitsForUnlockAndIsSentOnce() {
        var state = LifecycleState()
        XCTAssertEqual(state.willSleep(), [.sleep, .lock])
        XCTAssertEqual(state.awake(locked: true), [])
        XCTAssertEqual(state.screenUnlocked(), [.unlock, .wake])
        XCTAssertEqual(state.screenUnlocked(), [.unlock])
    }

    func testWakeBehindAnotherUserWaitsForThisOne() {
        var state = LifecycleState()
        _ = state.screenLocked()
        _ = state.willSleep()
        // Off console: CapturePolicy.isLocked says locked.
        let offConsole = CapturePolicy.isLocked(session: ["kCGSSessionOnConsoleKey": NSNumber(value: false)])
        XCTAssertTrue(offConsole && CapturePolicy.isLocked(session: nil))
        XCTAssertEqual(state.awake(locked: offConsole), [])
        XCTAssertEqual(state.screenUnlocked(), [.unlock, .wake])
    }

    func testWakeWithoutALock() {
        var state = LifecycleState()
        _ = state.willSleep()
        XCTAssertEqual(state.awake(locked: false), [.unlock, .wake])
    }

    func testUnlockBeforeTheWakeSettles() {
        var state = LifecycleState()
        _ = state.screenLocked()
        _ = state.willSleep()
        XCTAssertEqual(state.screenUnlocked(), [])
        XCTAssertEqual(state.awake(locked: false), [.unlock, .wake])
    }
}
