import XCTest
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
