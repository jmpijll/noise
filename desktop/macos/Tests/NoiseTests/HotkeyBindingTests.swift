import XCTest
import JavaScriptCore
@testable import Noise

final class HotkeyBindingTests: XCTestCase {
    func testBindings() throws {
        let binding = try HotkeyBinding(key: "KeyM", modifiers: ["shift", "control"], global: true).checked()
        XCTAssertEqual(binding.modifiers, ["control", "shift"])
        XCTAssertEqual(binding.keyCode, 46)
        XCTAssertEqual(binding.carbonModifiers, 0x1200)
        XCTAssertEqual(try HotkeyBinding(key: "F13").checked().keyCode, 105)
        XCTAssertEqual(try HotkeyBinding(key: "", global: true).checked(), .off)
        for bad in [HotkeyBinding(key: "KeyM"), HotkeyBinding(key: "KeyM", modifiers: ["shift"]), HotkeyBinding(key: "Nope", modifiers: ["control"]),
                    HotkeyBinding(key: "KeyM", modifiers: ["hyper"]), HotkeyBinding(key: "KeyQ", modifiers: ["command"])] {
            XCTAssertThrowsError(try bad.checked())
        }
    }

    func testBackgroundUseNeedsTheChoiceAndACall() {
        var binding = HotkeyBinding(key: "KeyM", modifiers: ["control"])
        XCTAssertFalse(binding.registers(connected: true, noiseInFront: false, callShown: true))
        binding.global = true
        XCTAssertTrue(binding.registers(connected: true, noiseInFront: false, callShown: true))
        XCTAssertFalse(binding.registers(connected: false, noiseInFront: false, callShown: true))
        XCTAssertFalse(binding.registers(connected: true, noiseInFront: true, callShown: true), "the page handles it")
        XCTAssertTrue(binding.registers(connected: true, noiseInFront: true, callShown: false))
    }
}

extension HotkeyBindingTests {
    func testDefaultsConflictsAndRepeats() throws {
        XCTAssertEqual(try VoiceShortcut(payload: [:]), .mute)
        XCTAssertThrowsError(try VoiceShortcut(payload: ["action": "quit"]))
        XCTAssertEqual(VoiceShortcut.mute.initial, HotkeyBinding(key: "KeyM", modifiers: ["shift", "command"]))
        XCTAssertTrue(VoiceShortcut.ptt.initial.isOff && VoiceShortcut.deafen.initial.isOff)
        XCTAssertThrowsError(try VoiceShortcut.ptt.check(HotkeyBinding(key: "KeyM", modifiers: ["shift", "command"], global: true),
                                                        against: [.mute: VoiceShortcut.mute.initial]))
        var latch = KeyLatch()
        for key in VoiceShortcut.allCases {
            XCTAssertTrue(latch.edge(key, down: true))
            XCTAssertFalse(latch.edge(key, down: true))
            XCTAssertTrue(latch.edge(key, down: false))
            XCTAssertFalse(latch.edge(key, down: false))
        }
    }

    func testTalkReleaseRequiresSynchronousAcknowledgement() throws {
        let js = try XCTUnwrap(JSContext())
        js.evaluateScript("""
            const location = {origin:'one'}, origin = 'one', detail = {pressed:false};
            function CustomEvent(name, options) { return options; }
            const window = {dispatchEvent:event => true};
            function send() { \(MacBridgeScript.talk) }
            """)
        XCTAssertFalse(js.evaluateScript("send()").toBool())
        XCTAssertTrue(js.evaluateScript("window.dispatchEvent=e=>!e.cancelable; send()").toBool())
        XCTAssertFalse(js.evaluateScript("detail.pressed=true; detail.expiresAt=0; send()").toBool())
        XCTAssertFalse(js.evaluateScript("detail.pressed=false; location.origin='two'; send()").toBool())
        XCTAssertNil(js.exception)
    }

    func testOnlyTheSourceVisitOwnsARemoteHold() throws {
        let a = ServerAddress("a.example")!.origin, b = ServerAddress("b.example")!.origin
        let visit = UUID()
        var call = HostCallState()
        call.connected = true
        XCTAssertNil(TalkHold(call: call, voice: b, document: 1, source: (a, visit), now: 0))
        call.pttId = UUID()
        XCTAssertNil(TalkHold(call: call, voice: a, document: 1, source: (a, visit), now: 0))
        let hold = try XCTUnwrap(TalkHold(call: call, voice: b, document: 1, source: (a, visit), now: 10))
        XCTAssertTrue(hold.owned(by: visit))
        XCTAssertFalse(hold.owned(by: UUID()))
        XCTAssertFalse(hold.owned(by: nil))
        XCTAssertEqual(hold.id, call.pttId)
        XCTAssertEqual(hold.deadline, 40)
        XCTAssertFalse(hold.valid(call.pttId, document: 1, now: 40))
    }

    func testTalkEndsOnTimeoutNewCallNewDocumentAndMicGuards() throws {
        let voice = ServerAddress("b.example")!.origin
        var call = HostCallState()
        call.connected = true
        call.pttId = UUID()
        let hold = try XCTUnwrap(TalkHold(call: call, voice: voice, document: 1, now: 0))
        XCTAssertTrue(hold.owned(by: nil))
        XCTAssertFalse(hold.owned(by: UUID()))
        XCTAssertTrue(hold.valid(call.talkTarget, document: 1, now: 29))
        XCTAssertFalse(hold.valid(call.talkTarget, document: 1, now: 30))
        XCTAssertFalse(hold.valid(call.talkTarget, document: 2, now: 1))
        XCTAssertFalse(hold.valid(UUID(), document: 1, now: 1))
        for key in [\HostCallState.connected, \.muted, \.deafened, \.listening, \.canToggle] {
            var changed = call
            changed[keyPath: key].toggle()
            XCTAssertFalse(hold.valid(changed.talkTarget, document: 1, now: 1))
        }
    }
}

extension HotkeyBindingTests {
    func testMissingReleaseAckCannotBePostponedByAnotherPress() throws {
        for count in [1, 100] {
            var delivery = TalkDelivery.idle
            let call = UUID()
            XCTAssertTrue(delivery.press(call))
            let ticket = try XCTUnwrap(delivery.release(call))
            for _ in 0..<count {
                XCTAssertFalse(delivery.press(call))
                XCTAssertNil(delivery.release(call))
            }
            XCTAssertTrue(delivery.beginStop(ticket))
            delivery.acknowledge(ticket) // WebKit is already stopping capture.
            XCTAssertFalse(delivery.press(call))
            delivery.stopped(ticket)
            XCTAssertTrue(delivery.press(call))
            let next = try XCTUnwrap(delivery.release(call))
            delivery.acknowledge(ticket)
            delivery.stopped(ticket)
            XCTAssertFalse(delivery.press(call))
            delivery.acknowledge(next)
            XCTAssertFalse(delivery.beginStop(next))
            XCTAssertTrue(delivery.press(call))
        }
    }

    func testNewDocumentIgnoresOldReleaseCallbacks() throws {
        var delivery = TalkDelivery.idle
        let call = UUID()
        XCTAssertTrue(delivery.press(call))
        let old = try XCTUnwrap(delivery.release(call))
        delivery = .idle
        XCTAssertNil(delivery.release(call))
        XCTAssertTrue(delivery.press(call))
        let current = try XCTUnwrap(delivery.release(call))
        delivery.acknowledge(old)
        XCTAssertFalse(delivery.beginStop(old))
        XCTAssertTrue(delivery.beginStop(current))
        delivery.stopped(old)
        XCTAssertFalse(delivery.press(call))
        delivery.stopped(current)
        XCTAssertTrue(delivery.press(call))
    }
}
