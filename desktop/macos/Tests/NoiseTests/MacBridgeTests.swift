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
        XCTAssertTrue(MacBridgeMethod.openServer.needsUserAction(change: nil))
        XCTAssertTrue(MacBridgeMethod.switchLiveInput.needsUserAction(change: nil))
        XCTAssertTrue(MacBridgeMethod.voiceKey.needsUserAction(change: nil))
        XCTAssertTrue(MacBridgeMethod.voiceKey.needsUserAction(change: nil, ptt: true))
        XCTAssertFalse(MacBridgeMethod.voiceKey.needsUserAction(change: nil, ptt: false))
        for change in ["source", "audio", "quality", "mute", "resume", "restoreAudio", "unknown", nil] {
            XCTAssertTrue(MacBridgeMethod.shareChange.needsUserAction(change: change), change ?? "nil")
        }
        XCTAssertFalse(MacBridgeMethod.shareChange.needsUserAction(change: "dismiss"))
        XCTAssertTrue(MacBridgeMethod.hotkey.needsUserAction(change: nil, global: true))
        XCTAssertFalse(MacBridgeMethod.hotkey.needsUserAction(change: nil, global: false))
        for method in MacBridgeMethod.allCases where method.needsUserAction(change: nil) {
            XCTAssertTrue(method.needsShown && method.needsUnlocked, method.rawValue)
        }
        for method in [MacBridgeMethod.shareStop, .servers, .removeServer, .reportUnread] {
            XCTAssertFalse(method.needsShown || method.needsUnlocked || method.needsUserAction(change: nil))
        }
        XCTAssertNil(MacBridgeMethod(rawValue: "clearMedia"))
    }

    func testUnreadLimitsAndServerSummaryFields() throws {
        XCTAssertEqual(try HostUnread(payload: [:]), .zero)
        XCTAssertEqual(try HostUnread(payload: ["dms": 3, "mentions": 5]), HostUnread(dms: 3, mentions: 5))
        XCTAssertEqual(try HostUnread(payload: ["dms": 999_999, "mentions": 2]), HostUnread(dms: HostUnread.maxCount, mentions: 2))
        XCTAssertEqual(try HostUnread(payload: ["dms": 1e19, "mentions": 2.9]), HostUnread(dms: HostUnread.maxCount, mentions: 2))
        XCTAssertEqual(try HostUnread(payload: ["dms": 0, "mentions": 0, "unread": true]).hasActivity, true)
        for bad: [String: Any] in [
            ["dms": -1],
            ["mentions": -5],
            ["dms": true],
            ["mentions": "3"],
            ["dms": Double.infinity],
            ["unread": 1],
        ] {
            XCTAssertThrowsError(try HostUnread(payload: bad))
        }

        let summary = HostServerSummary(origin: "https://a.example", name: "Alpha", dms: 2, mentions: 1, voice: true, sharing: false)
        let dict = summary.dictionary
        XCTAssertEqual(Set(dict.keys), Set(["origin", "name", "dms", "mentions", "voice", "sharing"]))
        XCTAssertEqual(dict["origin"] as? String, "https://a.example")
        XCTAssertEqual(dict["name"] as? String, "Alpha")
        XCTAssertEqual(dict["dms"] as? Int, 2)
        XCTAssertEqual(dict["mentions"] as? Int, 1)
        XCTAssertEqual(dict["voice"] as? Bool, true)
        XCTAssertEqual(dict["sharing"] as? Bool, false)
    }

    func testAClosedPageKeepsItsLastUnreadCount() {
        let a = ServerAddress("a.example")!.origin, b = ServerAddress("b.example")!.origin
        var kept = HostKeptUnread()
        XCTAssertEqual(kept.count(a, reported: nil), .zero)
        kept.keep(a, reported: HostUnread(dms: 2, mentions: 1))
        XCTAssertEqual(kept.count(a, reported: nil).total, 3)
        XCTAssertEqual(kept.count(b, reported: nil), .zero)
        XCTAssertEqual(kept.count(a, reported: .zero), .zero, "a new report replaces it")
        kept.keep(a, reported: nil)
        XCTAssertEqual(kept.count(a, reported: nil).total, 3, "closed again before it reported")
        kept.clear(a)
        XCTAssertEqual(kept.count(a, reported: nil), .zero)
    }

    func testVoiceKeyPayload() throws {
        XCTAssertEqual(try HostVoiceKey(payload: ["action": "toggle-mute"]), .toggleMute)
        XCTAssertEqual(try HostVoiceKey(payload: ["action": "toggle-deafen"]), .toggleDeafen)
        XCTAssertEqual(try HostVoiceKey(payload: ["ptt": true]), .ptt(true))
        XCTAssertEqual(try HostVoiceKey(payload: ["ptt": false]), .ptt(false))
        for bad: [String: Any] in [
            [:],
            ["action": "leave-call"],
            ["ptt": 1],
            ["ptt": "true"],
            ["action": "toggle-mute", "ptt": true],
        ] {
            XCTAssertThrowsError(try HostVoiceKey(payload: bad))
        }
    }

    func testOnlyAKeyPressWorksTheCallOnAnotherServer() throws {
        let a = ServerAddress("a.example")!.origin
        for payload in [#"{"action":"toggle-mute"}"#, #"{"action":"toggle-deafen"}"#, #"{"ptt":true}"#] {
            var action = HostUserAction()
            let call = try MacBridgeCall(body: ["method": "voiceKey", "payload": payload])
            func check() throws {
                try call.authorize(from: a, shown: a, voice: nil, locked: false, userAction: &action, now: 1)
            }
            XCTAssertThrowsError(try check())
            action.record(a, at: 1)
            XCTAssertThrowsError(try check(), "a click")
            action.record(a, at: 1, key: true)
            XCTAssertNoThrow(try check())
            XCTAssertThrowsError(try check(), "counts once")
        }
    }

    func testOnlyExplicitKeychainRetryCanInteract() throws {
        let a = ServerAddress("a.example")!.origin, b = ServerAddress("b.example")!.origin
        var action = HostUserAction()
        func check(_ payload: String, shown: ServerOrigin, locked: Bool = false) throws -> KeychainAccess {
            let call = try MacBridgeCall(body: ["method": "loadSession", "payload": payload])
            try call.authorize(from: a, shown: shown, voice: nil, locked: locked, userAction: &action, now: 1)
            return try call.keychainAccess
        }
        XCTAssertEqual(try check("{}", shown: b), .automatic)
        XCTAssertEqual(try check(#"{"retry":false}"#, shown: a), .automatic)
        let retry = #"{"retry":true}"#
        XCTAssertThrowsError(try check(retry, shown: a))
        action.record(a, at: 1)
        for bad in ["null", "1", "1e100", #""true""#, "[]", "true,\"other\":1"] {
            XCTAssertThrowsError(try check("{\"retry\":\(bad)}", shown: a))
        }
        XCTAssertThrowsError(try check(retry, shown: b))
        XCTAssertThrowsError(try check(retry, shown: a, locked: true))
        XCTAssertEqual(try check(retry, shown: a), .interactive)
        XCTAssertThrowsError(try check(retry, shown: a))
        XCTAssertTrue(MacBridgeScript.source(origin: a).contains("loadSession: (retry = false) => request('loadSession', { retry })"))
    }

    func testScriptIsBoundToItsOrigin() {
        let script = MacBridgeScript.source(origin: ServerAddress("a.example")!.origin)
        XCTAssertTrue(script.contains("a.example"))
        XCTAssertTrue(script.contains("features"))
        XCTAssertTrue(script.contains("\"servers\""))
        XCTAssertTrue(script.contains("\"voiceKey\""))
        XCTAssertTrue(script.contains("\"liveInputSwitch\""))
        XCTAssertFalse(script.contains("platform"))
    }
}

extension MacBridgeTests {
    func testStartAtLoginIsUserInitiatedAndUsesSystemState() throws {
        let a = ServerAddress("a.example")!.origin
        var action = HostUserAction()
        func check(_ payload: String, shown: Bool = true, locked: Bool = false) throws {
            let call = try MacBridgeCall(body: ["method": "startAtLogin", "payload": payload])
            try call.authorize(from: a, shown: shown ? a : nil, voice: nil, locked: locked, userAction: &action, now: 1)
        }
        let enable = #"{"enabled":true}"#
        try check("{}")
        XCTAssertThrowsError(try check(enable))
        action.record(a, at: 1)
        XCTAssertThrowsError(try check(enable, shown: false))
        XCTAssertThrowsError(try check(enable, locked: true))
        try check(enable)
        XCTAssertThrowsError(try check(enable))

        var state = LoginItem(.notRegistered), writes = 0
        func apply(_ payload: [String: Any]) throws -> LoginItem {
            try LoginItem.handle(payload, read: { state }, write: { enabled in
                writes += 1
                state = enabled ? LoginItem(.requiresApproval) : .off
            })
        }
        XCTAssertEqual(try apply([:]), .off)
        XCTAssertThrowsError(try apply(["enabled": 1]))
        XCTAssertEqual(writes, 0)
        XCTAssertEqual(try apply(["enabled": true]), .requiresApproval)
        XCTAssertEqual(try apply(["enabled": true]), .requiresApproval)
        XCTAssertEqual(writes, 1)
        state = LoginItem(.enabled)
        XCTAssertEqual(try apply([:]).event["state"], "enabled")
        XCTAssertEqual(try apply(["enabled": false]), .off)
        XCTAssertEqual(writes, 2)
    }
}
