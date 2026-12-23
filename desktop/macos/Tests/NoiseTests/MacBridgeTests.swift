import XCTest
@testable import Noise

final class MacBridgeTests: XCTestCase {
    func testOnlyKnownMethodsAndJSONObjects() throws {
        let call = try MacBridgeCall(body: ["method": "shareStop", "payload": "{\"startId\":\"x\"}"])
        XCTAssertEqual(call.method, .shareStop)
        XCTAssertEqual(try call.string("startId"), "x")
        for body: Any in ["shareStop", ["method": "eval", "payload": "{}"], ["method": "shareStop"], ["method": "shareStop", "payload": "[]"],
                          ["method": "shareStop", "payload": "{\"x\":\"" + String(repeating: "x", count: MacBridgeCall.maxLength) + "\"}"]] as [Any] {
            XCTAssertThrowsError(try MacBridgeCall(body: body))
        }
    }

    func testCaptureNeedsARealUserActionAndAnUnlockedMac() {
        XCTAssertTrue(MacBridgeMethod.shareStart.needsUserAction(change: nil))
        XCTAssertTrue(MacBridgeMethod.openLauncher.needsUserAction(change: nil))
        for change in ["source", "audio", "quality", "mute", "resume", "restoreAudio", "unknown", nil] {
            XCTAssertTrue(MacBridgeMethod.shareChange.needsUserAction(change: change), change ?? "nil")
        }
        XCTAssertFalse(MacBridgeMethod.shareChange.needsUserAction(change: "dismiss"))
        XCTAssertTrue(MacBridgeMethod.hotkey.needsUserAction(change: nil, global: true))
        XCTAssertFalse(MacBridgeMethod.hotkey.needsUserAction(change: nil, global: false))
        for method in MacBridgeMethod.allCases where method.needsUserAction(change: nil) {
            XCTAssertTrue(method.needsShown && method.needsUnlocked, method.rawValue)
        }
        for method in [MacBridgeMethod.shareStop, .clearMedia] {
            XCTAssertFalse(method.needsShown || method.needsUnlocked || method.needsUserAction(change: nil))
        }
    }

    func testScriptIsBoundToItsOrigin() {
        let script = MacBridgeScript.source(origin: ServerAddress("a.example")!.origin)
        XCTAssertTrue(script.contains("a.example"))
        XCTAssertFalse(script.contains("platform"))
    }
}
