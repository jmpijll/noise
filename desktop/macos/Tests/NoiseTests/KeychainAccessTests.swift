import LocalAuthentication
import Security
import XCTest
@testable import Noise

private final class FakeInteraction: KeychainInteraction {
    var allowed = true
    var getStatus = errSecSuccess
    var setStatus = errSecSuccess
    var writes = [Bool]()

    func get(_ allowed: inout DarwinBoolean) -> OSStatus {
        allowed = DarwinBoolean(self.allowed)
        return getStatus
    }

    func set(_ allowed: Bool) -> OSStatus {
        writes.append(allowed)
        if setStatus == errSecSuccess { self.allowed = allowed }
        return setStatus
    }
}

final class KeychainAccessTests: XCTestCase {
    func testAutomaticAccessSuppressesBothKeychainsAndRestoresPriorState() throws {
        let control = FakeInteraction()
        let gate = KeychainGate(control)
        let context = kSecUseAuthenticationContext as String
        let status = try gate.perform([:]) { query in
            XCTAssertFalse(control.allowed)
            XCTAssertEqual((query[context] as? LAContext)?.interactionNotAllowed, true)
            return errSecInteractionNotAllowed
        }
        XCTAssertEqual(status, errSecInteractionNotAllowed)
        XCTAssertEqual(control.writes, [false, true])
        XCTAssertTrue(control.allowed)
        XCTAssertThrowsError(try gate.perform([:]) { _ in throw CancellationError() })
        XCTAssertTrue(control.allowed)
        control.writes = []
        control.allowed = false
        _ = try gate.perform([:]) { _ in
            XCTAssertFalse(control.allowed)
            return errSecSuccess
        }
        XCTAssertFalse(control.allowed)
        XCTAssertTrue(control.writes.isEmpty)
        control.allowed = true
        _ = try gate.perform([:], access: .interactive) { query in
            XCTAssertTrue(control.allowed)
            XCTAssertNil(query[context])
            return errSecSuccess
        }
        XCTAssertTrue(control.writes.isEmpty)
    }

    func testNoAutomaticOperationIfPromptSuppressionFails() {
        for failedRead in [true, false] {
            let control = FakeInteraction()
            if failedRead { control.getStatus = errSecNotAvailable }
            else { control.setStatus = errSecNotAvailable }
            XCTAssertThrowsError(try KeychainGate(control).perform([:]) { _ in
                XCTFail("Could prompt")
                return errSecSuccess
            })
            XCTAssertTrue(control.allowed)
        }
    }
}
